//! Bounded TEML document loading. Section and model validation belong to the caller.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;
use serde_saphyr::{DuplicateKeyPolicy, MergeKeyPolicy};
use sha2::{Digest, Sha256};

const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 4 * MAX_DOCUMENT_BYTES;
const MAX_DOCUMENTS: usize = 64;
const ROOT: &str = "<root>";

/// A root and its direct parts, in declaration order.
#[derive(Debug)]
pub(crate) struct Source {
    /// SHA-256 of alternating labels and original UTF-8 contents, each prefixed
    /// by its byte length as a big-endian u64.
    pub revision: String,
    /// The root is always labelled `<root>`, independent of its location.
    pub documents: Vec<(String, Value)>,
}

impl Source {
    /// Parse one self-contained mapping without accessing the filesystem.
    pub(crate) fn parse(yaml: &str) -> Result<Self, String> {
        let root = document(yaml)?;
        if !includes(&root)?.is_empty() {
            return Err("include requires a file-backed root".into());
        }
        let mut hash = Sha256::new();
        frame(&mut hash, ROOT, yaml);
        Ok(Self {
            revision: format!("{:x}", hash.finalize()),
            documents: vec![(ROOT.into(), root)],
        })
    }

    /// Read a root and its parts from a stable directory tree. Paths are checked
    /// component by component; callers must prevent concurrent tree replacement.
    pub(crate) fn load(root: &Path) -> Result<Self, String> {
        let base = root.parent().ok_or("invalid root path")?;
        let mut remaining = MAX_TOTAL_BYTES;
        let mut seen = HashSet::new();
        let mut hash = Sha256::new();
        let mut read = |path: &Path, label: &str| -> Result<Value, String> {
            if !path.is_file() {
                return Err("expected a regular TEML file".into());
            }
            let file = File::open(path).map_err(|_| "cannot open TEML file")?;
            #[cfg(unix)]
            let identity = {
                use std::os::unix::fs::MetadataExt;
                let meta = file.metadata().map_err(|_| "cannot identify TEML file")?;
                (meta.dev(), meta.ino())
            };
            #[cfg(not(unix))]
            let identity = path
                .canonicalize()
                .map_err(|_| "cannot identify TEML file")?;
            if !seen.insert(identity) {
                return Err("duplicate TEML input".into());
            }
            let limit = remaining.min(MAX_DOCUMENT_BYTES);
            let mut yaml = String::new();
            let bytes = file
                .take(limit as u64 + 1)
                .read_to_string(&mut yaml)
                .map_err(|_| "cannot read UTF-8 TEML file")?;
            if bytes > limit {
                return Err("TEML input size limit exceeded".into());
            }
            remaining -= bytes;
            frame(&mut hash, label, &yaml);
            document(&yaml)
        };

        let root = read(root, ROOT)?;
        let parts = includes(&root)?;
        let mut documents = Vec::with_capacity(parts.len() + 1);
        documents.push((ROOT.into(), root));
        for (index, label) in parts.into_iter().enumerate() {
            let part = part_path(base, &label)
                .and_then(|path| read(&path, &label))
                .map_err(|reason| format!("include[{index}]: {reason}"))?;
            if ["include", "metadata", "apiVersion"]
                .iter()
                .any(|key| part.get(key).is_some())
            {
                return Err(format!("include[{index}]: part contains a root-only key"));
            }
            documents.push((label, part));
        }
        Ok(Self {
            revision: format!("{:x}", hash.finalize()),
            documents,
        })
    }
}

fn frame(hash: &mut Sha256, label: &str, yaml: &str) {
    for field in [label, yaml] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
}

fn document(yaml: &str) -> Result<Value, String> {
    if yaml.len() > MAX_DOCUMENT_BYTES {
        return Err("TEML document size limit exceeded".into());
    }
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_documents: 1,
            max_depth: 32,
            flow_nesting_limit: 32,
            max_aliases: 0,
            max_anchors: 0,
            max_nodes: 50_000,
            max_events: 100_000,
            max_total_scalar_bytes: MAX_DOCUMENT_BYTES,
        },
        duplicate_keys: DuplicateKeyPolicy::Error,
        merge_keys: MergeKeyPolicy::Error,
        reject_unsupported_tags: true,
        strict_booleans: true,
        strict_indentation: true,
        with_snippet: false,
    };
    let value: Value = serde_saphyr::from_str_with_options(yaml, options)
        .map_err(|_| "invalid YAML or TEML parsing limit exceeded")?;
    if !value.is_object() {
        return Err("expected one TEML mapping".into());
    }
    Ok(value)
}

fn includes(root: &Value) -> Result<Vec<String>, String> {
    let Some(include) = root.get("include") else {
        return Ok(Vec::new());
    };
    let items = include.as_array().ok_or("include must be a list")?;
    if items.len() >= MAX_DOCUMENTS {
        return Err("too many TEML inputs".into());
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| "expected an include path".into())
        })
        .collect()
}

fn part_path(base: &Path, label: &str) -> Result<PathBuf, String> {
    if label.len() > 4096
        || label == ROOT
        || label.contains([':', '\\'])
        || label.chars().any(char::is_control)
    {
        return Err("invalid relative include path".into());
    }
    let mut path = base.to_owned();
    for segment in label.split('/') {
        if segment.is_empty() || segment == ".." {
            return Err("invalid relative include path".into());
        }
        path.push(segment);
        let meta = fs::symlink_metadata(&path).map_err(|_| "cannot inspect include path")?;
        if meta.is_symlink() {
            return Err("symlink in include path".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if is_reparse_point(meta.file_attributes()) {
                return Err("reparse point in include path".into());
            }
        }
    }
    Ok(path)
}

// Junctions can redirect a directory without being symbolic links.
#[cfg(any(windows, test))]
fn is_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "teml-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn load(&self, yaml: &str) -> Result<Source, String> {
            let root = self.0.join("root.yaml");
            fs::write(&root, yaml).unwrap();
            Source::load(&root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn root_revision_is_location_independent_and_byte_exact() {
        let yaml = "include: []\n";
        let parsed = Source::parse(yaml).unwrap();
        let loaded = Tree::new().load(yaml).unwrap();
        assert_eq!(parsed.documents, loaded.documents);
        assert_eq!(parsed.documents[0].0, "<root>");
        assert_eq!(parsed.revision, loaded.revision);
        assert_eq!(
            parsed.revision,
            "6ff21804b6ef39432b543d7bcf51e85f971cd3d7bbeb3e746d28b3782519f9c2"
        );
        assert_ne!(
            parsed.revision,
            Source::parse("include: []\r\n").unwrap().revision
        );
    }

    #[test]
    fn parts_keep_declaration_order_and_contribute_exact_bytes() {
        let tree = Tree::new();
        fs::create_dir(tree.0.join("parts")).unwrap();
        let part = tree.0.join("parts/z");
        fs::write(&part, "x-test: on").unwrap();
        fs::write(tree.0.join("a"), "{}").unwrap();
        let yaml = "include: [parts/z, a]";
        assert!(Source::parse(yaml).is_err());
        let source = tree.load(yaml).unwrap();
        assert_eq!(
            source
                .documents
                .iter()
                .map(|(label, _)| label.as_str())
                .collect::<Vec<_>>(),
            [ROOT, "parts/z", "a"]
        );
        assert_eq!(source.documents[1].1["x-test"], "on");
        fs::write(part, "x-test: on # comment").unwrap();
        assert_ne!(source.revision, tree.load(yaml).unwrap().revision);
    }

    #[test]
    fn rejects_malformed_or_ambiguous_yaml_without_echoing_input() {
        for yaml in [
            "",
            "[]",
            "null",
            "secret: [",
            "{}\n---\n{}",
            "{}\n---\n",
            "a: {secret: 1, secret: 2}",
            "a: &secret 1\nb: *secret",
            "a: &secret 1",
            "a: !secret value",
            "a: .inf",
            "a: {<<: {b: 1}}",
            "include: null",
            "include: secret",
            "include: [1]",
        ] {
            assert!(
                !Source::parse(yaml).unwrap_err().contains("secret"),
                "{yaml}"
            );
        }
    }

    #[test]
    fn rejects_root_only_keys_in_parts_even_when_empty() {
        let tree = Tree::new();
        for yaml in ["include: []", "metadata: null", "apiVersion: null"] {
            fs::write(tree.0.join("part"), yaml).unwrap();
            assert!(tree.load("include: [part]").is_err());
        }
        fs::write(tree.0.join("part"), [0xff]).unwrap();
        assert!(tree.load("include: [part]").is_err());
    }

    #[test]
    fn rejects_unsafe_paths_and_repeated_files() {
        let tree = Tree::new();
        fs::write(tree.0.join("part"), "{}").unwrap();
        for label in [
            "",
            "/part",
            "../part",
            "./../part",
            "C:/part",
            "a\\part",
            "a\npart",
            ".//part",
            "https://example.org",
            "<root>",
        ] {
            assert_eq!(
                part_path(&tree.0, label).unwrap_err(),
                "invalid relative include path",
                "{label:?}"
            );
        }
        for paths in ["part, part", "part, ./part", "root.yaml", "missing", "."] {
            assert!(tree.load(&format!("include: [{paths}]")).is_err());
        }
    }

    #[test]
    fn include_path_limit_counts_utf8_bytes_before_filesystem_lookup() {
        let tree = Tree::new();
        let label = "é".repeat(2048);
        assert_eq!(
            part_path(&tree.0, &label).unwrap_err(),
            "cannot inspect include path"
        );
        assert_eq!(
            part_path(&tree.0, &(label + "x")).unwrap_err(),
            "invalid relative include path"
        );
    }

    #[test]
    fn windows_junctions_are_distinct_from_ordinary_directories() {
        const DIRECTORY: u32 = 0x10;
        assert!(!is_reparse_point(DIRECTORY));
        assert!(is_reparse_point(DIRECTORY | 0x400));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_at_any_level_and_duplicate_hard_links() {
        use std::os::unix::fs::symlink;
        let tree = Tree::new();
        fs::write(tree.0.join("part"), "{}").unwrap();
        symlink("part", tree.0.join("link")).unwrap();
        symlink(".", tree.0.join("dir")).unwrap();
        fs::hard_link(tree.0.join("part"), tree.0.join("other")).unwrap();
        for paths in ["link", "dir/part", "part, other"] {
            assert!(tree.load(&format!("include: [{paths}]")).is_err());
        }
    }

    #[test]
    fn enforces_yaml_depth_and_node_budgets() {
        let deep = format!("a: {}0{}", "[".repeat(40), "]".repeat(40));
        assert!(Source::parse(&deep).is_err());
        assert!(Source::parse(&format!("a: [{}]", "0,".repeat(50_001))).is_err());
    }

    #[test]
    fn accepts_one_mib_but_rejects_one_extra_byte_even_in_a_comment() {
        let tree = Tree::new();
        let full = String::from("{} #") + &"x".repeat(1_048_576 - 4);
        assert_eq!(
            Source::parse(&full).unwrap().revision,
            tree.load(&full).unwrap().revision
        );
        let oversized = full + "x";
        assert_eq!(
            Source::parse(&oversized).unwrap_err(),
            "TEML document size limit exceeded"
        );
        assert_eq!(
            tree.load(&oversized).unwrap_err(),
            "TEML input size limit exceeded"
        );
    }

    #[test]
    fn four_mib_total_includes_the_root_and_the_last_part() {
        let tree = Tree::new();
        let root = "include: [a, b, c, d]";
        let full = String::from("{} #") + &"x".repeat(1_048_576 - 4);
        for part in ["a", "b", "c"] {
            fs::write(tree.0.join(part), &full).unwrap();
        }
        let last = &full[..full.len() - root.len()];
        fs::write(tree.0.join("d"), last).unwrap();
        assert_eq!(tree.load(root).unwrap().documents.len(), 5);
        fs::write(tree.0.join("d"), format!("{last}x")).unwrap();
        assert_eq!(
            tree.load(root).unwrap_err(),
            "include[3]: TEML input size limit exceeded"
        );
    }

    #[test]
    fn document_count_includes_the_root() {
        let tree = Tree::new();
        let parts: Vec<_> = (1..64).map(|i| format!("part{i}")).collect();
        for part in &parts {
            fs::write(tree.0.join(part), "{}").unwrap();
        }
        let root = format!("include: [{}]", parts.join(", "));
        assert_eq!(tree.load(&root).unwrap().documents.len(), 64);
        let many = format!("include: [{}]", "part,".repeat(64));
        assert_eq!(tree.load(&many).unwrap_err(), "too many TEML inputs");
    }
}
