use syn::{Attribute, Error, Field, LitStr, Token};

use crate::{ModelComponentKind, has_stream_marker};

pub(super) enum ModelMarker {
    Origin,
    Default,
    Absence,
    Assumption(LitStr),
}

pub(super) fn reject_misplaced_markers(attrs: &[Attribute]) -> syn::Result<()> {
    for attr in attrs {
        if attr.path().is_ident("model") || attr.path().is_ident("stream") {
            return Err(Error::new_spanned(
                attr,
                "EventCore: model and stream markers require a named struct field",
            ));
        }
    }
    Ok(())
}

pub(super) fn is_stream(field: &Field) -> syn::Result<bool> {
    if !has_stream_marker(field)? {
        return Ok(false);
    }
    if let Some(duplicate) = field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("stream"))
        .nth(1)
    {
        return Err(Error::new_spanned(
            duplicate,
            "EventCore: duplicate #[stream] marker",
        ));
    }
    Ok(true)
}

pub(super) fn parse(field: &Field, kind: ModelComponentKind) -> syn::Result<Option<ModelMarker>> {
    let mut marker = None;
    for attr in field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("model"))
    {
        attr.parse_nested_meta(|meta| {
            if marker.is_some() {
                return Err(meta.error("EventCore: only one model marker is allowed per field"));
            }
            marker = Some(if meta.path.is_ident("origin") {
                if !matches!(kind, ModelComponentKind::Input) {
                    return Err(meta.error("EventCore: origin requires ModelInput"));
                }
                if meta.input.peek(Token![=]) {
                    let role = meta.value()?.parse::<syn::Ident>()?;
                    if !matches!(
                        role.to_string().as_str(),
                        "external" | "actor" | "session" | "generated"
                    ) {
                        return Err(Error::new_spanned(
                            role,
                            "EventCore: expected external, actor, session, or generated origin",
                        ));
                    }
                }
                ModelMarker::Origin
            } else if meta.path.is_ident("assumption") {
                let name = meta.value()?.parse::<LitStr>()?;
                if name.value().trim().is_empty() {
                    return Err(Error::new_spanned(
                        name,
                        "EventCore: assumption name cannot be blank",
                    ));
                }
                ModelMarker::Assumption(name)
            } else if meta.path.is_ident("default")
                || meta.path.is_ident("constant")
                || meta.path.is_ident("absence")
            {
                if !matches!(kind, ModelComponentKind::State) {
                    return Err(meta.error("EventCore: initialization recipes require ModelState"));
                }
                if meta.path.is_ident("absence") {
                    ModelMarker::Absence
                } else {
                    ModelMarker::Default
                }
            } else {
                return Err(meta.error("EventCore: unknown model marker"));
            });
            Ok(())
        })?;
        if attr.meta.require_list()?.tokens.is_empty() {
            return Err(Error::new_spanned(
                attr,
                "EventCore: expected a model marker",
            ));
        }
    }
    if matches!(kind, ModelComponentKind::State)
        && !matches!(marker, Some(ModelMarker::Default | ModelMarker::Absence))
    {
        return Err(Error::new_spanned(
            field,
            "EventCore: #[derive(ModelState)] requires #[model(default)], #[model(absence)], or #[model(constant)] on every field",
        ));
    }
    Ok(marker)
}
