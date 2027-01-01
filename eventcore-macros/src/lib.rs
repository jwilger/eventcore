//! Procedural macros for [EventCore], the event sourcing library in the
//! `eventcore` crate.
//!
//! Applications do not depend on this crate. The `macros` feature of
//! `eventcore`, which is on by default, re-exports
//! [`#[derive(Command)]`](derive@Command) and [`#[derive(StreamIdentity)]`](derive@StreamIdentity). The
//! code every macro here generates names its traits and types through
//! `::eventcore::` paths. A crate that uses these macros must therefore depend
//! on `eventcore` under that name; depending on `eventcore-macros` and
//! `eventcore-types` alone does not compile.
//!
//! ```
//! use eventcore::{Command, CommandStreams, StreamId};
//!
//! // A loan reads and writes two streams: the copy's and the member's.
//! #[derive(Command)]
//! struct LendCopy {
//!     #[stream]
//!     copy: StreamId,
//!     #[stream]
//!     member: StreamId,
//! }
//!
//! let command = LendCopy {
//!     copy: StreamId::try_new("copy-7").expect("valid stream id"),
//!     member: StreamId::try_new("member-12").expect("valid stream id"),
//! };
//! assert_eq!(command.stream_declarations().len(), 2);
//! ```
//!
//! # Macros
//!
//! | Macro | Feature | Purpose |
//! | --- | --- | --- |
//! | [`#[derive(Command)]`](derive@Command) with `#[stream]` | none | Implements `CommandStreams` from the fields that name a command's streams |
//! | [`#[derive(StreamIdentity)]`](derive@StreamIdentity) | none | Lets a newtype around a `StreamId` name a stream in a command |
//! | `ModelInput`, `ModelCommand`, `ModelEvent`, `ModelState`, `ModelReadModel`, `ModelEffect`, `ModelOutput` with `#[model(...)]` | `experimental-modeling` | Declare the fields of a modeled component and generate its builder |
//! | `mapping!` | `experimental-modeling` | Declares how one modeled field is computed from others |
//!
//! `require!`, the macro that turns a failed condition into a refusal inside a
//! command, is a declarative macro defined in `eventcore` itself and is
//! documented there.
//!
//! # Feature flags
//!
//! | Feature | Default | Effect |
//! | --- | --- | --- |
//! | `experimental-modeling` | Off | Compiles the modeling derives and `mapping!`. Turn it on through the `experimental-modeling` feature of `eventcore`, which also provides the `eventcore::model` module the generated code needs |
//!
//! Everything behind `experimental-modeling` is outside EventCore's
//! compatibility guarantee and may change or disappear in any release. The
//! guide chapter [What experimental means] states the policy.
//!
#![cfg_attr(
    feature = "experimental-modeling",
    doc = "\nSee [`ModelInput`](derive@ModelInput), [`ModelCommand`](derive@ModelCommand), [`ModelEvent`](derive@ModelEvent), [`ModelState`](derive@ModelState), [`ModelReadModel`](derive@ModelReadModel), [`ModelEffect`](derive@ModelEffect), [`ModelOutput`](derive@ModelOutput) and [`mapping!`].\n"
)]
//! # Further reading
//!
//! [Streams and consistency boundaries] explains what declaring a stream
//! commits a command to, and [The modeling layer and model check] is the guide
//! to the experimental macros.
//!
//! [EventCore]: https://docs.rs/eventcore
//! [What experimental means]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/overview.md
//! [Streams and consistency boundaries]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/streams.md
//! [The modeling layer and model check]: https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/modeling.md

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
#[cfg(feature = "experimental-modeling")]
use quote::format_ident;
use quote::quote;
use syn::{
    Data, DeriveInput, Error, Field, Fields, Meta, parse_macro_input, punctuated::Punctuated,
};
#[cfg(feature = "experimental-modeling")]
use syn::{
    Path, Token, Type,
    parse::{Parse, ParseStream},
};

/// Derives [`CommandStreams`] for a command struct from its `#[stream]` fields.
///
/// A command declares the streams that form its consistency boundary:
/// [`execute`] reads every declared stream before the command decides, and
/// the append succeeds only if none of them has changed since. Mark each
/// field that names such a stream with `#[stream]` and the derive
/// writes the `CommandStreams` implementation that reports them. The decision
/// itself is a [`CommandLogic`] implementation you write by hand.
///
/// Applications use this derive as `eventcore::Command`.
///
/// # Examples
///
/// ```
/// use eventcore::{Command, CommandStreams, StreamId};
///
/// #[derive(Command)]
/// struct LendCopy {
///     #[stream]
///     copy: StreamId,
///     #[stream]
///     member: StreamId,
///     loan_days: u64,
/// }
///
/// let copy = StreamId::try_new("copy-7").expect("valid stream id");
/// let member = StreamId::try_new("member-12").expect("valid stream id");
/// let command = LendCopy {
///     copy: copy.clone(),
///     member: member.clone(),
///     loan_days: 21,
/// };
///
/// let declared: Vec<StreamId> = command.stream_declarations().iter().cloned().collect();
/// assert_eq!(declared, [copy, member]);
/// # assert_eq!(command.loan_days, 21);
/// ```
///
/// # The `#[stream]` attribute
///
/// `#[stream]` is written bare, on a named field, and takes no arguments.
/// The field must implement `eventcore::StreamIdentity`. This includes
/// [`StreamId`], its aliases, and newtypes that [derive](derive@StreamIdentity)
/// or implement the trait. For a generic field, supply the bound yourself.
/// Fields without the attribute are ignored, and at least one field must
/// carry it.
///
/// # What is generated
///
/// The derive generates one `impl ::eventcore::CommandStreams` block for the
/// struct. Its `stream_declarations` method clones the IDs in the order the
/// struct declares them and returns them as [`StreamDeclarations`]. Two
/// marked fields that hold the same stream ID at run time declare that stream
/// once, at the position of the first. Nothing else is generated: the struct
/// gets no constructor and no `CommandLogic` implementation.
///
/// The set of streams is fixed by the command's field values. A command that
/// learns of further streams from the events it reads adds them with a
/// [`StreamResolver`], and a command whose streams are held in a collection
/// implements `CommandStreams` by hand.
///
/// # Generic commands
///
/// The generated implementation preserves lifetime, type and const parameters
/// and the struct's `where` clause. It adds no bounds to unmarked fields.
///
/// ```
/// use eventcore::{Command, CommandStreams, StreamId};
///
/// #[derive(Command)]
/// struct Tagged<T> {
///     #[stream]
///     copy: StreamId,
///     tag: T,
/// }
///
/// let copy = StreamId::try_new("copy-7").unwrap();
/// let command = Tagged { copy, tag: 42 };
/// assert_eq!(command.stream_declarations().len(), 1);
/// assert_eq!(command.tag, 42);
/// ```
///
/// # Restrictions
///
/// The [crate-level requirement](crate) to depend on `eventcore` under that
/// name applies here. With the dependency renamed or missing, the derive
/// fails with an unresolved path error (E0433).
///
/// # Compile errors
///
/// Each message is reported at the struct's name unless the table says
/// otherwise.
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: #[derive(Command)] can only be applied to structs, not enums or unions` | The derive is on an enum or a union |
/// | `EventCore: #[derive(Command)] requires named fields; tuple structs are not supported` | The struct is a tuple struct or a unit struct |
/// | `EventCore: #[derive(Command)] requires at least one #[stream] field; mark a field implementing StreamIdentity` | No field carries `#[stream]` |
/// | `EventCore: #[stream] fields must implement StreamIdentity` | A marked field lacks the trait implementation |
/// | `EventCore: #[stream] does not accept parameters` | Reported at the attribute: it was written as `#[stream(...)]` or `#[stream = ...]` |
///
/// ```compile_fail
/// use eventcore::{Command, StreamId};
///
/// #[derive(Command)]
/// struct AcquireCopy {
///     copy: StreamId, // no #[stream] field
///     title: String,
/// }
/// ```
///
/// [`CommandStreams`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandStreams.html
/// [`CommandLogic`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html
/// [`StreamDeclarations`]: https://docs.rs/eventcore/latest/eventcore/struct.StreamDeclarations.html
/// [`StreamResolver`]: https://docs.rs/eventcore/latest/eventcore/trait.StreamResolver.html
/// [`StreamId`]: https://docs.rs/eventcore/latest/eventcore/struct.StreamId.html
/// [`execute`]: https://docs.rs/eventcore/latest/eventcore/fn.execute.html
#[proc_macro_derive(Command, attributes(stream))]
pub fn command(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match expand_command(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand_command(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let fields = extract_named_fields(input)?;
    let stream_exprs = collect_stream_fields(fields)?;

    if stream_exprs.is_empty() {
        return Err(Error::new_spanned(
            ident,
            "EventCore: #[derive(Command)] requires at least one #[stream] field; mark a field implementing StreamIdentity",
        ));
    }

    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::eventcore::CommandStreams for #ident #ty_generics #where_clause {
            fn stream_declarations(&self) -> ::eventcore::StreamDeclarations {
                let mut streams = ::std::vec::Vec::new();
                for stream in [ #( #stream_exprs ),* ] {
                    if !streams.contains(&stream) {
                        streams.push(stream);
                    }
                }
                ::eventcore::StreamDeclarations::try_from_streams(streams)
                .expect("valid stream declarations generated by #[derive(Command)]")
            }
        }
    })
}

/// Ensures the derive target is a struct with named fields and returns them for
/// further validation.
fn extract_named_fields(input: &DeriveInput) -> syn::Result<&Punctuated<Field, syn::token::Comma>> {
    let Data::Struct(data_struct) = &input.data else {
        return Err(Error::new_spanned(
            &input.ident,
            "EventCore: #[derive(Command)] can only be applied to structs, not enums or unions",
        ));
    };

    let Fields::Named(fields) = &data_struct.fields else {
        return Err(Error::new_spanned(
            &input.ident,
            "EventCore: #[derive(Command)] requires named fields; tuple structs are not supported",
        ));
    };

    Ok(&fields.named)
}

/// Walks the struct fields, validating #[stream] usages and producing the
/// expressions used in the generated CommandStreams impl.
fn collect_stream_fields(
    fields: &Punctuated<Field, syn::token::Comma>,
) -> syn::Result<Vec<TokenStream2>> {
    let mut stream_exprs = Vec::new();

    for field in fields {
        if has_stream_marker(field)? {
            stream_exprs.push(stream_expression(field)?);
        }
    }

    Ok(stream_exprs)
}

/// Returns true when the field carries a valid #[stream] attribute.
fn has_stream_marker(field: &Field) -> syn::Result<bool> {
    let mut marked = false;

    for attr in &field.attrs {
        if attr.path().is_ident("stream") {
            if !matches!(&attr.meta, Meta::Path(_)) {
                return Err(Error::new_spanned(
                    attr,
                    "EventCore: #[stream] does not accept parameters",
                ));
            }

            marked = true;
        }
    }

    Ok(marked)
}

/// Borrow the domain identity and clone just its stream ID.
fn stream_expression(field: &Field) -> syn::Result<TokenStream2> {
    let Some(field_ident) = &field.ident else {
        return Err(Error::new_spanned(
            field,
            "EventCore: #[derive(Command)] requires named fields",
        ));
    };

    // Keep `self` in the receiver's syntax context even if macro_rules!
    // supplied the field name. Locate trait errors at the field itself.
    let span = proc_macro2::Span::call_site().located_at(field_ident.span());
    Ok(quote::quote_spanned! {span=>
        ::eventcore::StreamIdentity::as_stream_id(&self.#field_ident).clone()
    })
}

/// Derives `eventcore::StreamIdentity` for a newtype that wraps a stream ID.
///
/// A `#[stream]` field of a [command](derive@Command) may have
/// any type that implements `StreamIdentity`. Wrapping `StreamId` in one
/// newtype per kind of stream makes a copy's stream and a member's stream
/// different Rust types, so a mapping cannot route one into the other.
///
/// The derive accepts a struct with exactly one field, named or unnamed,
/// whose type implements `StreamIdentity` (`StreamId` does, and so does
/// another derived newtype). The generated `as_stream_id` returns the inner
/// value's stream ID.
///
/// ```
/// use eventcore::{StreamId, StreamIdentity};
///
/// #[derive(StreamIdentity)]
/// struct CopyStream(StreamId);
///
/// let copy = CopyStream(StreamId::try_new("copy-7").expect("valid stream id"));
/// assert_eq!(copy.as_stream_id().as_ref(), "copy-7");
/// ```
///
/// # Compile errors
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: #[derive(StreamIdentity)] does not support generic owners` | The struct has generic parameters |
/// | `EventCore: #[derive(StreamIdentity)] requires a single-field newtype` | The struct has no field or more than one |
/// | `EventCore: #[derive(StreamIdentity)] can only be applied to structs` | The derive is on an enum or a union |
///
/// A field whose type does not implement `StreamIdentity` fails with rustc's
/// trait-bound error E0277 at the derive.
#[proc_macro_derive(StreamIdentity)]
pub fn stream_identity(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match expand_stream_identity(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

fn expand_stream_identity(input: &DeriveInput) -> syn::Result<TokenStream2> {
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.ident,
            "EventCore: #[derive(StreamIdentity)] does not support generic owners",
        ));
    }

    let access = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => quote! { &self.0 },
            Fields::Named(fields) if fields.named.len() == 1 => {
                let field = fields
                    .named
                    .first()
                    .and_then(|field| field.ident.as_ref())
                    .ok_or_else(|| {
                        Error::new_spanned(
                            fields,
                            "EventCore: expected a named stream identity field",
                        )
                    })?;
                quote! { &self.#field }
            }
            _ => {
                return Err(Error::new_spanned(
                    &input.ident,
                    "EventCore: #[derive(StreamIdentity)] requires a single-field newtype",
                ));
            }
        },
        _ => {
            return Err(Error::new_spanned(
                &input.ident,
                "EventCore: #[derive(StreamIdentity)] can only be applied to structs",
            ));
        }
    };
    let ident = &input.ident;

    Ok(quote! {
        impl ::eventcore::StreamIdentity for #ident {
            fn as_stream_id(&self) -> &::eventcore::StreamId {
                ::eventcore::StreamIdentity::as_stream_id(#access)
            }
        }
    })
}

/// Derives a modeled input: a struct whose fields enter the model from
/// outside it.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// An input is where a form submission, a session or a generated identifier
/// first becomes modeled data. The derive implements the marker trait
/// `eventcore::model::ModelInput` and generates the builder described under
/// [What every modeling derive generates](#what-every-modeling-derive-generates).
///
/// # Field markers
///
/// `#[model(origin)]` declares that a field's value comes from outside the
/// model. It makes the field a root, which the model check accepts without a
/// mapping, and gives its builder setter a parameter of the field's own type.
/// The marker may carry one of four labels, `origin = external`, `actor`,
/// `session` or `generated`. A label documents the source for the reader: the
/// derive checks its spelling and otherwise ignores it. `origin` is accepted
/// only by this derive.
///
/// ```
/// #[derive(eventcore::ModelInput)]
/// struct Payload {
///     #[model(origin = external)]
///     amount: u64,
/// }
/// let _ = Payload::model_builder().amount(42);
/// ```
///
/// An unmarked field is not a root. Its setter accepts only a value
/// produced for that exact field, which a [`mapping!`] returns, so passing a
/// plain value fails with E0277 (`IntoFieldValue` is not implemented):
///
/// ```compile_fail,E0277
/// #[derive(eventcore::ModelInput)]
/// struct Payload {
///     amount: u64,
/// }
/// let _ = Payload::model_builder().amount(42);
/// ```
///
/// `#[model(assumption = "name")]` is accepted by every modeling derive
/// except [`ModelState`](derive@ModelState). It
/// records that the field's value is produced where the modeling layer cannot
/// follow, under a name that the model check must be told to allow
/// (`CheckOptions::allow_assumption`). The name must be a non-blank string
/// literal. Use the same name for fields from the same trusted source;
/// one approval covers them all. As with `origin`, the setter accepts the
/// field's plain value. This does not grant approval to the checker.
///
/// ```
/// #[derive(eventcore::ModelReadModel)]
/// struct Account {
///     #[model(assumption = "native-sql")]
///     balance: u64,
/// }
/// let account = Account::model_builder().balance(42).build();
/// assert_eq!(account.as_ref().balance, 42);
/// ```
///
/// A field carries at most one `#[model(...)]` marker.
///
/// # What every modeling derive generates
///
/// Applied to a struct with named fields, each of `ModelInput`,
/// [`ModelCommand`](derive@ModelCommand), [`ModelEvent`](derive@ModelEvent),
/// [`ModelState`](derive@ModelState),
/// [`ModelReadModel`](derive@ModelReadModel),
/// [`ModelEffect`](derive@ModelEffect) and
/// [`ModelOutput`](derive@ModelOutput) generates:
///
/// - An implementation of the trait of the same name in `eventcore::model`.
/// - `Type::model_builder()`, which returns a builder with one setter per
///   field, named after the field. Each setter can be called once, and
///   `build()` exists only when every field has been set, so a forgotten
///   field is the compile error E0599 (no method named `build`). `build()`
///   returns `eventcore::model::Modeled<Type>`, or `ModeledCommand<Type>` for
///   a `ModelCommand`. The builder is a hidden struct named `<Type>Builder`,
///   declared beside the type, so that name must be free.
/// - Hidden items that [`mapping!`] uses: a module named
///   `__eventcore_model_<type name in lowercase>` holding one marker type per
///   field, and associated functions whose names start with
///   `__eventcore_model_`. Two modeled types in one module whose names
///   differ only in case, such as `FooBar` and `Foobar`, collide on that
///   module name.
/// - With the `experimental-model-check` feature of `eventcore`, one
///   registered descriptor per field for `eventcore::model::check` to read.
///   Without that feature nothing is registered. A descriptor identifies its
///   field as `Type.field` by the type's bare name, so two modeled types
///   with the same name in different modules fail the check with `ECM002`.
///
/// # Restrictions shared by the modeling derives
///
/// The type cannot be generic. It may be local to a function, including a
/// test. Field and variant payload types resolve in the owner's scope.
///
/// ```
/// use eventcore::ModelInput;
/// fn main() {
///     struct Local(u8);
///     #[derive(ModelInput)]
///     struct Form {
///         #[model(origin)]
///         value: Local,
///     }
///     let input = Form::model_builder().value(Local(7)).build();
///     assert_eq!(input.as_ref().value.0, 7);
/// }
/// ```
///
/// `#[model(...)]` belongs on named struct fields only, and every modeling
/// derive rejects it on the type itself, on enum variants and on variant
/// payloads. `#[stream]` is registered only by
/// [`ModelCommand`](derive@ModelCommand), which rejects it in the same
/// places. Under any other modeling derive rustc rejects it first, with
/// `cannot find attribute `stream` in this scope`.
///
/// # Compile errors
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: modeled component owners cannot be generic in the experimental API` | The type has generic parameters |
/// | `EventCore: this modeled component derive requires a named struct` | The derive is on an enum (other than `ModelEvent` or `ModelEffect`) or a union |
/// | `EventCore: modeled component builders require named fields; use a named payload struct for enum variants` | The struct is a tuple struct or a unit struct |
/// | `EventCore: model and stream markers require a named struct field` | `#[model(...)]`, or under `ModelCommand` `#[stream]`, is on the type, an enum variant or a variant payload |
/// | `expected attribute arguments in parentheses: #[model(...)]` | The attribute is the bare `#[model]` |
/// | `expected string literal` | The assumption name is not quoted, as in `assumption = name` |
/// | `EventCore: only one model marker is allowed per field` | A field has two markers, in one attribute or in two |
/// | `EventCore: expected a model marker` | The attribute is the empty `#[model()]` |
/// | `EventCore: unknown model marker` | The marker is none of `origin`, `assumption`, `default`, `constant`, `absence` |
/// | `EventCore: origin requires ModelInput` | `origin` is used with another derive |
/// | `EventCore: expected external, actor, session, or generated origin` | `origin = ...` names another label |
/// | `EventCore: assumption name cannot be blank` | `assumption = ""` or only whitespace |
/// | `EventCore: initialization recipes require ModelState` | `default`, `constant` or `absence` is used with another derive |
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelInput, attributes(model))]
pub fn model_input(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::Input)
}

/// Derives a modeled command: a command whose fields each have a declared
/// source and whose streams are declared with `#[stream]`.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive generates what [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes, with two differences. The builder's `build()` returns
/// `eventcore::model::ModeledCommand<Type>`, the value to pass to `execute`
/// once the type implements `ModelCommandLogic`. And the derive implements
/// `CommandStreams` from the `#[stream]` fields, as
/// [`#[derive(Command)]`](derive@Command) does, so do not derive both on one
/// type.
///
/// A `#[stream]` field here may have any type that implements
/// `eventcore::model::StreamIdentity`: `StreamId` itself or a newtype that
/// [derives it](derive@StreamIdentity). At least one field must carry the
/// attribute, each field may carry it once, and it takes no arguments. Two
/// stream fields that hold the same stream ID at run time declare it once.
///
/// No field of a command is a root, so every field needs a [`mapping!`] that
/// targets it, or a `#[model(assumption = "...")]` marker.
///
/// ```
/// use eventcore::{CommandStreams, ModelCommand, ModelInput, StreamId, mapping};
///
/// #[derive(ModelInput)]
/// struct AcquisitionForm {
///     #[model(origin = external)]
///     copy: StreamId,
///     #[model(origin = external)]
///     title: String,
/// }
///
/// #[derive(ModelCommand)]
/// struct AcquireCopy {
///     #[stream]
///     copy: StreamId,
///     title: String,
/// }
///
/// mapping! { FormCopy: AcquisitionForm.copy => AcquireCopy.copy using clone; }
/// mapping! { FormTitle: AcquisitionForm.title => AcquireCopy.title using clone; }
///
/// fn main() {
///     let form = AcquisitionForm::model_builder()
///         .copy(StreamId::try_new("copy-7").expect("valid stream id"))
///         .title("Dune".to_owned())
///         .build();
///
///     // Each setter takes only the value a mapping produced for that field.
///     let command = AcquireCopy::model_builder()
///         .copy(FormCopy::apply(form.as_ref()))
///         .title(FormTitle::apply(form.as_ref()))
///         .build();
///
///     assert_eq!(command.stream_declarations().len(), 1);
///     assert_eq!(command.as_ref().title, "Dune");
/// }
/// ```
///
/// # Compile errors
///
/// In addition to the [shared errors](derive@ModelInput#compile-errors):
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: #[derive(ModelCommand)] requires at least one #[stream] semantic stream field` | No field carries `#[stream]` |
/// | `EventCore: duplicate #[stream] marker` | One field carries `#[stream]` twice |
/// | `EventCore: #[stream] does not accept parameters` | The attribute was written with arguments |
///
/// A `#[stream]` field whose type does not implement `StreamIdentity` fails
/// with rustc's trait-bound error E0277.
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelCommand, attributes(model, stream))]
pub fn model_command(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::Command)
}

/// Derives a modeled event: an event type whose fields each have a declared
/// source.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive implements the marker trait `eventcore::model::ModelEvent`. It
/// does not implement `Event`, which the type still needs to be stored: write
/// that implementation, and the `serde` derives it requires, as for any other
/// event.
///
/// On a struct with named fields the derive generates what
/// [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes. No event field is a root, so each needs a [`mapping!`] that
/// targets it or a `#[model(assumption = "...")]` marker.
///
/// On an enum, every variant must be a unit variant or carry exactly one
/// unnamed payload. The derive generates no builder. It generates one
/// constructor per variant, `Type::model_variant_<variant name in lowercase>`,
/// which returns `Modeled<Type>`. The constructor of a payload variant takes
/// the value a mapping produced for that variant, and the variant counts as
/// one modeled field named `Type.Variant` that can be the target of a mapping
/// and never a source. Unit variants take no argument and register no field.
///
/// ```
/// use eventcore::{ModelEvent, ModelInput, mapping};
///
/// #[derive(ModelInput)]
/// struct ReturnDesk {
///     #[model(origin = external)]
///     barcode: String,
/// }
///
/// #[derive(Debug, PartialEq, ModelEvent)]
/// enum CopyEvent {
///     Returned(String),
///     Withdrawn,
/// }
///
/// mapping! { ReturnedBarcode: ReturnDesk.barcode => CopyEvent.Returned using clone; }
///
/// fn main() {
///     let desk = ReturnDesk::model_builder().barcode("copy-7".to_owned()).build();
///
///     let returned = CopyEvent::model_variant_returned(ReturnedBarcode::apply(desk.as_ref()));
///     assert_eq!(returned.into_inner(), CopyEvent::Returned("copy-7".to_owned()));
///
///     let withdrawn = CopyEvent::model_variant_withdrawn();
///     assert_eq!(withdrawn.into_inner(), CopyEvent::Withdrawn);
/// }
/// ```
///
/// # Compile errors
///
/// In addition to the [shared errors](derive@ModelInput#compile-errors):
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: modeled enum variants must be unit variants or have one typed payload; use a named payload struct for multiple fields` | A variant has named fields or more than one unnamed field |
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelEvent, attributes(model))]
pub fn model_event(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::Event)
}

/// Derives a modeled command state: the state a modeled command folds its
/// events into, with a declared starting value for every field.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive implements `eventcore::model::ModelState`, whose `initial()`
/// builds the state a command has before it has seen any event, and generates
/// the builder that
/// [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes for the states that follow.
///
/// Every field must carry exactly one of three markers, which only this
/// derive accepts:
///
/// | Marker | Initial value | Field type |
/// | --- | --- | --- |
/// | `#[model(default)]` | `Default::default()` | Must implement `Default` |
/// | `#[model(constant)]` | `Default::default()`; it behaves exactly as `default` and takes no value | Must implement `Default` |
/// | `#[model(absence)]` | `None` | Must be an `Option` |
///
/// State fields are roots: the model check accepts them without a mapping. A
/// [`mapping!`] that targets one declares how an event changes it.
///
/// ```
/// use eventcore::ModelState;
/// use eventcore::model::ModelState as _;
///
/// #[derive(ModelState)]
/// struct ShelfState {
///     #[model(absence)]
///     title: Option<String>,
///     #[model(default)]
///     times_lent: u32,
/// }
///
/// fn main() {
///     let state = ShelfState::initial();
///     assert_eq!(state.as_ref().title, None);
///     assert_eq!(state.as_ref().times_lent, 0);
/// }
/// ```
///
/// # Compile errors
///
/// In addition to the [shared errors](derive@ModelInput#compile-errors):
///
/// | Message | Cause |
/// | --- | --- |
/// | `EventCore: #[derive(ModelState)] requires #[model(default)], #[model(absence)], or #[model(constant)] on every field` | A field has no marker, or has `assumption`, which a state field cannot use |
///
/// `#[model(absence)]` on a field that is not an `Option` fails with rustc's
/// mismatched-types error E0308 at the field, and `default` on a type without
/// `Default` fails with E0277.
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelState, attributes(model))]
pub fn model_state(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::State)
}

/// Derives a modeled read model: the data a modeled projection maintains.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive implements the marker trait `eventcore::model::ModelReadModel`
/// and generates what
/// [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes. It accepts a struct with named fields and the
/// `#[model(assumption = "...")]` marker only.
///
/// No read-model field is a root. A field that an effect updates from its own
/// earlier value needs an independent starting value. An approved assumption
/// can supply it, or a mapping without any `previous` source can supply it.
/// [`mapping!`] shows a seed mapping and a step using `previous(Type.field)`.
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelReadModel, attributes(model))]
pub fn model_read_model(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::ReadModel)
}

/// Derives a modeled effect: the change one event makes to a read model.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive implements the marker trait `eventcore::model::ModelEffect`. On
/// a struct with named fields it generates what
/// [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes; on an enum it follows the rules and generates the
/// `model_variant_*` constructors that [`ModelEvent`](derive@ModelEvent)
/// documents. It accepts the `#[model(assumption = "...")]` marker only, and
/// no effect field is a root.
///
/// To apply an effect through `InMemoryProjectionSink`, also implement
/// `eventcore::model::ModelEffectApplication` for it by hand.
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelEffect, attributes(model))]
pub fn model_effect(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::Effect)
}

/// Derives a modeled output: what a screen or an API response shows, rendered
/// from a read model.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// The derive implements the marker trait `eventcore::model::ModelOutput` and
/// generates what
/// [`ModelInput`](derive@ModelInput#what-every-modeling-derive-generates)
/// describes. It accepts a struct with named fields and the
/// `#[model(assumption = "...")]` marker only, and no output field is a root.
/// A model with no output field at all draws the warning `ECM101` from the
/// model check.
#[cfg(feature = "experimental-modeling")]
#[proc_macro_derive(ModelOutput, attributes(model))]
pub fn model_output(input: TokenStream) -> TokenStream {
    model_component(input, ModelComponentKind::Output)
}

#[cfg(feature = "experimental-modeling")]
mod model_marker;

#[cfg(feature = "experimental-modeling")]
#[derive(Clone, Copy)]
enum ModelComponentKind {
    Input,
    Command,
    Event,
    State,
    ReadModel,
    Effect,
    Output,
}

#[cfg(feature = "experimental-modeling")]
fn model_component(input: TokenStream, kind: ModelComponentKind) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    match expand_model_component(&input, kind) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[cfg(feature = "experimental-modeling")]
fn expand_model_component(
    input: &DeriveInput,
    kind: ModelComponentKind,
) -> syn::Result<TokenStream2> {
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.ident,
            "EventCore: modeled component owners cannot be generic in the experimental API",
        ));
    }

    use model_marker::ModelMarker;

    model_marker::reject_misplaced_markers(&input.attrs)?;
    let marker_trait = match kind {
        ModelComponentKind::Input => quote! { ::eventcore::model::ModelInput },
        ModelComponentKind::Command => quote! { ::eventcore::model::ModelCommand },
        ModelComponentKind::Event => quote! { ::eventcore::model::ModelEvent },
        ModelComponentKind::State => quote! { ::eventcore::model::ModelState },
        ModelComponentKind::ReadModel => quote! { ::eventcore::model::ModelReadModel },
        ModelComponentKind::Effect => quote! { ::eventcore::model::ModelEffect },
        ModelComponentKind::Output => quote! { ::eventcore::model::ModelOutput },
    };
    let ident = &input.ident;
    let visibility = &input.vis;
    let marker_visibility = marker_visibility(visibility);

    let Data::Struct(data) = &input.data else {
        if let Data::Enum(data) = &input.data
            && matches!(kind, ModelComponentKind::Event | ModelComponentKind::Effect)
        {
            for variant in &data.variants {
                model_marker::reject_misplaced_markers(&variant.attrs)?;
                for field in &variant.fields {
                    model_marker::reject_misplaced_markers(&field.attrs)?;
                }
                if matches!(&variant.fields, Fields::Unit)
                    || matches!(&variant.fields, Fields::Unnamed(fields) if fields.unnamed.len() == 1)
                {
                    continue;
                }
                return Err(Error::new_spanned(
                    &variant.fields,
                    "EventCore: modeled enum variants must be unit variants or have one typed payload; use a named payload struct for multiple fields",
                ));
            }
            let role = if matches!(kind, ModelComponentKind::Event) {
                "event"
            } else {
                "effect"
            };
            return Ok(expand_modeled_enum(
                ident,
                visibility,
                marker_trait,
                data,
                role,
            ));
        }

        return Err(Error::new_spanned(
            ident,
            "EventCore: this modeled component derive requires a named struct",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(Error::new_spanned(
            ident,
            "EventCore: modeled component builders require named fields; use a named payload struct for enum variants",
        ));
    };

    let fields: Vec<&Field> = named.named.iter().collect();
    let mut markers = Vec::new();
    let mut stream_fields = Vec::new();
    let mut field_idents = Vec::new();
    for field in &fields {
        let name = field.ident.as_ref().expect("named fields");
        field_idents.push(name.clone());
        markers.push(model_marker::parse(field, kind)?);
        // Other components may share fields with a separate #[derive(Command)].
        if matches!(kind, ModelComponentKind::Command) && model_marker::is_stream(field)? {
            stream_fields.push(name);
        }
    }
    let field_types: Vec<_> = fields.iter().map(|field| &field.ty).collect();
    let state_idents: Vec<_> = field_idents
        .iter()
        .map(|field| format_ident!("{}State", pascal_case(field)))
        .collect();
    let marker_idents: Vec<_> = field_idents
        .iter()
        .map(|field| format_ident!("{}Field", pascal_case(field)))
        .collect();
    let module_ident = format_ident!("__eventcore_model_{}", ident.to_string().to_lowercase());
    let builder_ident = format_ident!("{}Builder", ident);
    let getter_idents: Vec<_> = field_idents
        .iter()
        .map(|field| format_ident!("__eventcore_model_get_{field}"))
        .collect();
    let value_idents: Vec<_> = field_idents
        .iter()
        .map(|field| format_ident!("__eventcore_model_value_{field}"))
        .collect();

    let label_idents: Vec<_> = field_idents
        .iter()
        .map(|field| format_ident!("__eventcore_model_field_{field}"))
        .collect();

    let indexes = field_idents
        .iter()
        .map(|field| format_ident!("__eventcore_model_index_{field}"));
    let ordinals = 0..field_idents.len();
    let field_markers = quote! {
        #[doc(hidden)]
        #visibility mod #module_ident {
            #( #marker_visibility struct #marker_idents; )*
        }
        #( impl ::eventcore::model::ModelField for #module_ident::#marker_idents {
            type Value = #field_types;
        }
        impl ::eventcore::model::ModelFieldAt<#ordinals> for #ident {
            type Marker = #module_ident::#marker_idents;
        }
        impl #ident {
            #[doc(hidden)]
            #visibility const fn #indexes() -> usize { #ordinals }
        } )*
    };

    let accessors = quote! {
        impl #ident {
            #( #[doc(hidden)]
            #visibility const fn #label_idents() -> &'static str { concat!(stringify!(#ident), ".", stringify!(#field_idents)) }

            #[doc(hidden)]
            #visibility fn #getter_idents(&self) -> &#field_types {
                &self.#field_idents
            }

            #[doc(hidden)]
            #visibility fn #value_idents(
                value: #field_types,
            ) -> ::eventcore::model::FieldValue<#module_ident::#marker_idents> {
                ::eventcore::model::FieldValue::from_value(value)
            } )*
        }
    };

    let builder = expand_model_builder(ModelBuilderSpec {
        ident,
        builder_ident: &builder_ident,
        module_ident: &module_ident,
        field_idents: &field_idents,
        field_types: &field_types,
        state_idents: &state_idents,
        marker_idents: &marker_idents,
        visibility,
        accepts_raw_values: &markers
            .iter()
            .map(|marker| {
                matches!(
                    marker,
                    Some(ModelMarker::Origin | ModelMarker::Assumption(_))
                )
            })
            .collect::<Vec<_>>(),
        is_command: matches!(kind, ModelComponentKind::Command),
    });

    let state_initialization = if matches!(kind, ModelComponentKind::State) {
        let initial_values = markers
            .iter()
            .zip(&field_idents)
            .map(|(marker, name)| match marker {
                Some(ModelMarker::Absence) => {
                    quote::quote_spanned! {name.span()=> ::core::option::Option::None }
                }
                _ => quote! { ::core::default::Default::default() },
            });

        quote! {
            impl ::eventcore::model::ModelState for #ident {
                fn initial() -> ::eventcore::model::Modeled<Self> {
                    ::eventcore::model::Modeled::from_built(Self {
                        #( #field_idents: #initial_values, )*
                    })
                }
            }
        }
    } else {
        quote! {}
    };

    let role = match kind {
        ModelComponentKind::Input => "input",
        ModelComponentKind::Command => "command",
        ModelComponentKind::Event => "event",
        ModelComponentKind::State => "state",
        ModelComponentKind::ReadModel => "read_model",
        ModelComponentKind::Effect => "effect",
        ModelComponentKind::Output => "output",
    };
    let roots = markers.iter().map(|marker| {
        matches!(
            marker,
            Some(ModelMarker::Origin | ModelMarker::Default | ModelMarker::Absence)
        )
    });
    let registration = quote! {
        #( ::eventcore::__eventcore_register_model_descriptor!(
            field,
            #role,
            stringify!(#ident),
            stringify!(#field_idents),
            #roots,
        ); )*
    };
    let assumption_registration =
        field_idents
            .iter()
            .zip(&markers)
            .filter_map(|(field, marker)| {
                let Some(ModelMarker::Assumption(name)) = marker else {
                    return None;
                };
                Some(quote! {
                    ::eventcore::__eventcore_register_model_descriptor!(
                        assumption,
                        #name,
                        concat!(stringify!(#ident), ".", stringify!(#field)),
                    );
                })
            });

    let streams = if matches!(kind, ModelComponentKind::Command) {
        if stream_fields.is_empty() {
            return Err(Error::new_spanned(
                ident,
                "EventCore: #[derive(ModelCommand)] requires at least one #[stream] semantic stream field",
            ));
        }
        quote! {
            impl ::eventcore::CommandStreams for #ident {
                fn stream_declarations(&self) -> ::eventcore::StreamDeclarations {
                    let mut streams = ::std::vec::Vec::new();
                    #( {
                        let stream = ::eventcore::model::StreamIdentity::as_stream_id(&self.#stream_fields).clone();
                        if !streams.contains(&stream) {
                            streams.push(stream);
                        }
                    } )*
                    ::eventcore::StreamDeclarations::try_from_streams(streams)
                        .expect("modeled command derives at least one stream")
                }
            }
        }
    } else {
        quote! {}
    };

    let marker_impl = if matches!(kind, ModelComponentKind::State) {
        quote! {}
    } else {
        quote! { impl #marker_trait for #ident {} }
    };

    Ok(quote! {
        #marker_impl
        #field_markers
        #accessors
        #builder
        #state_initialization
        #streams
        #registration
        #(#assumption_registration)*
    })
}

#[cfg(feature = "experimental-modeling")]
fn expand_modeled_enum(
    ident: &syn::Ident,
    visibility: &syn::Visibility,
    marker_trait: TokenStream2,
    data: &syn::DataEnum,
    role: &'static str,
) -> TokenStream2 {
    let marker_visibility = marker_visibility(visibility);
    let module_ident = format_ident!("__eventcore_model_{}", ident.to_string().to_lowercase());
    let payload_variants: Vec<_> = data
        .variants
        .iter()
        .filter_map(|variant| match &variant.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => Some((
                variant.ident.clone(),
                fields.unnamed.first().expect("one payload").ty.clone(),
            )),
            _ => None,
        })
        .collect();
    let payload_markers: Vec<_> = payload_variants
        .iter()
        .map(|(variant, _)| format_ident!("{}Field", pascal_case(variant)))
        .collect();
    let payload_variants_idents: Vec<_> = payload_variants
        .iter()
        .map(|(variant, _)| variant)
        .collect();
    let payload_types: Vec<_> = payload_variants.iter().map(|(_, ty)| ty).collect();
    let indexes = payload_variants_idents
        .iter()
        .map(|variant| format_ident!("__eventcore_model_index_{variant}"));
    let ordinals = 0..payload_variants_idents.len();
    let payload_value_fns: Vec<_> = payload_variants_idents
        .iter()
        .map(|variant| format_ident!("__eventcore_model_value_{variant}"))
        .collect();
    let payload_label_idents: Vec<_> = payload_variants_idents
        .iter()
        .map(|variant| format_ident!("__eventcore_model_field_{variant}"))
        .collect();
    let payload_constructor_fns: Vec<_> = payload_variants_idents
        .iter()
        .map(|variant| format_ident!("model_variant_{}", variant.to_string().to_lowercase()))
        .collect();
    let unit_variants: Vec<_> = data
        .variants
        .iter()
        .filter(|variant| matches!(variant.fields, Fields::Unit))
        .map(|variant| variant.ident.clone())
        .collect();
    let unit_constructor_fns: Vec<_> = unit_variants
        .iter()
        .map(|variant| format_ident!("model_variant_{}", variant.to_string().to_lowercase()))
        .collect();

    quote! {
        impl #marker_trait for #ident {}

        #[doc(hidden)]
        #visibility mod #module_ident {
            #( #marker_visibility struct #payload_markers; )*
        }
        #( impl ::eventcore::model::ModelField for #module_ident::#payload_markers {
            type Value = #payload_types;
        }
        impl ::eventcore::model::ModelFieldAt<#ordinals> for #ident {
            type Marker = #module_ident::#payload_markers;
        }
        impl #ident {
            #[doc(hidden)]
            #visibility const fn #indexes() -> usize { #ordinals }
        } )*

        impl #ident {
            #( #[doc(hidden)]
            #visibility const fn #payload_label_idents() -> &'static str { concat!(stringify!(#ident), ".", stringify!(#payload_variants_idents)) }

            #[doc(hidden)]
            #visibility fn #payload_value_fns(
                value: #payload_types,
            ) -> ::eventcore::model::FieldValue<#module_ident::#payload_markers> {
                ::eventcore::model::FieldValue::from_value(value)
            }

            #[must_use]
            #visibility fn #payload_constructor_fns(
                value: impl ::eventcore::model::IntoFieldValue<#module_ident::#payload_markers>,
            ) -> ::eventcore::model::Modeled<Self> {
                ::eventcore::model::Modeled::from_built(Self::#payload_variants_idents(
                    value.into_field_value().into_inner(),
                ))
            } )*

            #( #[must_use]
            #visibility fn #unit_constructor_fns() -> ::eventcore::model::Modeled<Self> {
                ::eventcore::model::Modeled::from_built(Self::#unit_variants)
            } )*
        }

        #( ::eventcore::__eventcore_register_model_descriptor!(
            field,
            #role,
            stringify!(#ident),
            stringify!(#payload_variants_idents),
            false,
        ); )*
    }
}

#[cfg(feature = "experimental-modeling")]
struct ModelBuilderSpec<'a> {
    ident: &'a syn::Ident,
    builder_ident: &'a syn::Ident,
    module_ident: &'a syn::Ident,
    field_idents: &'a [syn::Ident],
    field_types: &'a [&'a Type],
    state_idents: &'a [syn::Ident],
    marker_idents: &'a [syn::Ident],
    visibility: &'a syn::Visibility,
    accepts_raw_values: &'a [bool],
    is_command: bool,
}

#[cfg(feature = "experimental-modeling")]
fn expand_model_builder(spec: ModelBuilderSpec<'_>) -> TokenStream2 {
    let ModelBuilderSpec {
        ident,
        builder_ident,
        module_ident,
        field_idents,
        field_types,
        state_idents,
        marker_idents,
        visibility,
        accepts_raw_values,
        is_command,
    } = spec;
    let initial_states = field_idents
        .iter()
        .map(|_| quote! { ::eventcore::model::Unset });
    let initial_values = field_idents
        .iter()
        .map(|field| quote! { #field: ::eventcore::model::Unset });

    let setters = field_idents.iter().enumerate().map(|(index, field)| {
        let others: Vec<_> = state_idents
            .iter()
            .enumerate()
            .filter_map(|(other_index, state)| (other_index != index).then_some(state))
            .collect();
        let input_states = state_idents.iter().enumerate().map(|(other_index, state)| {
            if other_index == index {
                quote! { ::eventcore::model::Unset }
            } else {
                quote! { #state }
            }
        });
        let output_states = state_idents.iter().enumerate().map(|(other_index, state)| {
            if other_index == index {
                let marker = &marker_idents[index];
                quote! { ::eventcore::model::Set<::eventcore::model::FieldValue<#module_ident::#marker>> }
            } else {
                quote! { #state }
            }
        });
        let output_values = field_idents.iter().enumerate().map(|(other_index, other_field)| {
            if other_index == index {
                if accepts_raw_values[index] {
                    quote! { #other_field: ::eventcore::model::Set::new(::eventcore::model::FieldValue::from_value(value)) }
                } else {
                    quote! { #other_field: ::eventcore::model::Set::new(value.into_field_value()) }
                }
            } else {
                quote! { #other_field: self.#other_field }
            }
        });
        let marker = &marker_idents[index];
        let field_type = field_types[index];
        let argument = if accepts_raw_values[index] {
            quote! { value: #field_type }
        } else {
            quote! { value: impl ::eventcore::model::IntoFieldValue<#module_ident::#marker> }
        };

        quote! {
            impl<#(#others),*> #builder_ident<#(#input_states),*> {
                #visibility fn #field(self, #argument) -> #builder_ident<#(#output_states),*> {
                    #builder_ident {
                        #( #output_values, )*
                    }
                }
            }
        }
    });
    let set_states = marker_idents.iter().map(|marker| {
        quote! { ::eventcore::model::Set<::eventcore::model::FieldValue<#module_ident::#marker>> }
    });
    let built_fields = field_idents.iter().map(|field| {
        quote! { #field: self.#field.into_inner().into_inner() }
    });
    let finish = if is_command {
        quote! { ::eventcore::model::ModeledCommand::from_built(#ident { #( #built_fields, )* }) }
    } else {
        quote! { ::eventcore::model::Modeled::from_built(#ident { #( #built_fields, )* }) }
    };
    let output = if is_command {
        quote! { ::eventcore::model::ModeledCommand<#ident> }
    } else {
        quote! { ::eventcore::model::Modeled<#ident> }
    };

    quote! {
        #[doc(hidden)]
        #visibility struct #builder_ident<#(#state_idents = ::eventcore::model::Unset),*> {
            #( #field_idents: #state_idents, )*
        }

        impl #ident {
            #[must_use]
            #visibility fn model_builder() -> #builder_ident<#(#initial_states),*> {
                #builder_ident {
                    #( #initial_values, )*
                }
            }
        }

        #( #setters )*

        impl #builder_ident<#(#set_states),*> {
            #[must_use]
            #visibility fn build(self) -> #output {
                #finish
            }
        }
    }
}

#[cfg(feature = "experimental-modeling")]
fn pascal_case(ident: &syn::Ident) -> syn::Ident {
    let mut value = String::new();
    for segment in ident.to_string().split('_') {
        let mut characters = segment.chars();
        if let Some(first) = characters.next() {
            value.extend(first.to_uppercase());
            value.extend(characters);
        }
    }
    format_ident!("{value}")
}

#[cfg(feature = "experimental-modeling")]
fn marker_visibility(visibility: &syn::Visibility) -> TokenStream2 {
    match visibility {
        // The marker is one module below its owner. Resolve relative scopes
        // from the owner's module, not from that generated child.
        syn::Visibility::Inherited => quote! { pub(super) },
        syn::Visibility::Restricted(scope) if scope.path.segments[0].ident == "self" => {
            quote! { pub(super) }
        }
        syn::Visibility::Restricted(scope) if scope.path.segments[0].ident == "super" => {
            let path = &scope.path;
            quote! { pub(in super::#path) }
        }
        _ => quote! { #visibility },
    }
}

/// Declares how one modeled field is computed from other modeled fields.
///
/// **Experimental.** Requires the `experimental-modeling` feature and is
/// outside EventCore's compatibility guarantee.
///
/// A mapping is both the function that produces the field's value at run time
/// and, with the `experimental-model-check` feature of `eventcore`, a
/// registered edge of the graph that `eventcore::model::check` validates.
///
/// # Syntax
///
/// Each invocation declares exactly one mapping and ends with a semicolon:
///
/// ```text
/// mapping! { Name: SOURCES => Owner.field using TRANSFORM; }
/// ```
///
/// `Name` becomes a unit struct with one associated function, `Name::apply`.
/// Both default to `pub(crate)`. To specify their visibility, put a Rust
/// visibility before `Name` inside the invocation, for example `pub` or
/// `pub(super)`. Mapping names must be unique across the checked program.
///
/// `SOURCES` is one `Owner.field`, or a parenthesised, comma-separated list
/// of them. `Owner` is a path to a type with a modeling derive and `field` is
/// one of its named fields. Source and target owners may use qualified paths,
/// imports, re-exports or type aliases. A source may be wrapped as
/// `previous(Owner.field)` to say that the mapping reads the value the field
/// had before this step. That is how a field is computed from its own earlier
/// value without forming a cycle. The model check requires an independent
/// seed from roots or approved assumptions, directly or through mappings
/// that use no `previous` source.
///
/// The target, `Owner.field`, is a named field of a modeled struct or a
/// payload variant of a modeled enum. It cannot be wrapped in `previous`.
///
/// `TRANSFORM` is one of:
///
/// | Transform | Computes | `Name::apply` returns |
/// | --- | --- | --- |
/// | `clone` | A clone of the single source field | `FieldValue<Target>` |
/// | `copy` | A copy of the single source field | `FieldValue<Target>` |
/// | a function path | The function called with a reference to each source field, in order | `FieldValue<Target>` |
/// | `try path, error = E` | The same, for a function that returns `Result<T, E>` | `Result<FieldValue<Target>, E>` |
///
/// The bare words `clone` and `copy` always select the built-in transforms.
/// To call a function of your own with one of those names, write a qualified
/// path such as `domain::clone`.
///
/// # What is generated
///
/// `Name::apply` takes a reference to the source's owner, or for several
/// sources one tuple of references to their owners in the order listed. It
/// returns an `eventcore::model::FieldValue` tagged with the target field,
/// which only the corresponding mapped setter or `model_variant_*`
/// constructor accepts. Origin and assumption setters take plain values;
/// use `.into_inner()` to pass a mapping result to one. To expose a mapping
/// to another crate, make its owners and any error type public and export it:
///
/// ```
/// mod types {
///     #[derive(eventcore::ModelInput)]
///     pub struct Input { #[model(origin)] pub title: String }
///     #[derive(eventcore::ModelOutput)]
///     pub struct Output { pub title: String }
/// }
/// use types::{Input, Output as View};
/// eventcore::mapping! { pub Show: Input.title => View.title using clone; }
/// fn main() {
///     let input = Input::model_builder().title("Dune".into()).build();
///     let view = View::model_builder().title(Show::apply(input.as_ref())).build();
///     assert_eq!(view.as_ref().title, "Dune");
/// }
/// ```
///
/// ```
/// use eventcore::{ModelEffect, ModelInput, ModelReadModel, mapping};
///
/// #[derive(ModelInput)]
/// struct EmptyCatalog {
///     #[model(origin = generated)]
///     titles: Vec<String>,
/// }
///
/// #[derive(ModelInput)]
/// struct Shelving {
///     #[model(origin = external)]
///     title: String,
/// }
///
/// #[derive(ModelEffect)]
/// struct TitleShelved {
///     title: String,
/// }
///
/// #[derive(ModelReadModel)]
/// struct Catalog {
///     titles: Vec<String>,
/// }
///
/// #[derive(Debug, PartialEq)]
/// struct BlankTitle;
///
/// fn non_blank(title: &String) -> Result<String, BlankTitle> {
///     let title = title.trim();
///     if title.is_empty() {
///         return Err(BlankTitle);
///     }
///     Ok(title.to_owned())
/// }
///
/// fn with_title(titles: &Vec<String>, title: &String) -> Vec<String> {
///     let mut titles = titles.clone();
///     titles.push(title.clone());
///     titles
/// }
///
/// // A fallible function of one source.
/// mapping! { ShelvedTitle: Shelving.title => TitleShelved.title using try non_blank, error = BlankTitle; }
/// // The seed: the catalog's titles without any earlier value.
/// mapping! { StartEmpty: EmptyCatalog.titles => Catalog.titles using clone; }
/// // The step: the earlier titles and the effect's title give the new titles.
/// mapping! {
///     AddTitle: (previous(Catalog.titles), TitleShelved.title) => Catalog.titles
///         using with_title;
/// }
///
/// fn main() {
///     let seed = EmptyCatalog::model_builder().titles(Vec::new()).build();
///     let catalog = Catalog::model_builder()
///         .titles(StartEmpty::apply(seed.as_ref()))
///         .build();
///
///     let desk = Shelving::model_builder().title(" Dune ".to_owned()).build();
///     let effect = TitleShelved::model_builder()
///         .title(ShelvedTitle::apply(desk.as_ref()).expect("the title is not blank"))
///         .build();
///
///     let catalog = Catalog::model_builder()
///         .titles(AddTitle::apply((catalog.as_ref(), effect.as_ref())))
///         .build();
///     assert_eq!(catalog.as_ref().titles, ["Dune"]);
/// }
/// ```
///
/// # Compile errors
///
/// | Message | Cause |
/// | --- | --- |
/// | ``EventCore: expected `using` `` | The word after the target is not `using` |
/// | ``EventCore: expected `error = ErrorType` `` | The word after the comma in a `try` transform is not `error` |
/// | ``EventCore: `previous(...)` is only allowed on mapping sources`` | The target is wrapped in `previous` |
/// | ``EventCore: expected `previous(...)` `` | A source is wrapped in a call with another name |
/// | ``EventCore: nested `previous(...)` is not supported`` | `previous(previous(...))` |
/// | `EventCore: invalid previous field reference` | `previous(...)` holds more than one field reference |
/// | `EventCore: mappings require at least one source field` | The source list is `()` |
/// | ``EventCore: `using clone` and `using copy` require exactly one source field`` | A built-in transform is used with several sources |
///
/// Errors in what a mapping refers to come from rustc. An owner without a
/// modeling derive, or a field it does not have, fails with an unresolved
/// name such as `__eventcore_model_get_<field>`. A transform whose result
/// does not have the target field's type, or whose parameters are not
/// references to the source fields' types, fails with the mismatched-types
/// error E0308.
#[cfg(feature = "experimental-modeling")]
#[proc_macro]
pub fn mapping(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as MappingDefinition);

    match expand_mapping(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

#[cfg(feature = "experimental-modeling")]
struct MappingDefinition {
    visibility: syn::Visibility,
    name: syn::Ident,
    sources: Vec<MappingField>,
    target: MappingField,
    transform: MappingTransform,
}

#[cfg(feature = "experimental-modeling")]
struct MappingField {
    owner: Path,
    field: syn::Ident,
    previous: bool,
}

#[cfg(feature = "experimental-modeling")]
enum MappingTransform {
    Clone,
    Copy,
    Function(Path),
    Fallible { function: Path, error: Box<Type> },
}

#[cfg(feature = "experimental-modeling")]
impl Parse for MappingDefinition {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let visibility = if input.peek(Token![pub]) {
            input.parse()?
        } else {
            syn::parse_quote!(pub(crate))
        };
        let name = input.parse()?;
        let _ = input.parse::<Token![:]>()?;
        let sources = if input.peek(syn::token::Paren) {
            let content;
            syn::parenthesized!(content in input);
            Punctuated::<MappingField, Token![,]>::parse_terminated(&content)?
                .into_iter()
                .collect()
        } else {
            vec![input.parse()?]
        };
        let _ = input.parse::<Token![=>]>()?;
        if input.peek(syn::Ident) && input.peek2(syn::token::Paren) {
            return Err(
                input.error("EventCore: `previous(...)` is only allowed on mapping sources")
            );
        }
        let target = input.parse()?;
        let using: syn::Ident = input.parse()?;
        if using != "using" {
            return Err(Error::new_spanned(using, "EventCore: expected `using`"));
        }

        let transform = if input.peek(Token![try]) {
            let _ = input.parse::<Token![try]>()?;
            let function = input.parse()?;
            let _ = input.parse::<Token![,]>()?;
            let error_name: syn::Ident = input.parse()?;
            if error_name != "error" {
                return Err(Error::new_spanned(
                    error_name,
                    "EventCore: expected `error = ErrorType`",
                ));
            }
            let _ = input.parse::<Token![=]>()?;
            let error = Box::new(input.parse()?);
            MappingTransform::Fallible { function, error }
        } else {
            let function: Path = input.parse()?;
            if function.is_ident("clone") {
                MappingTransform::Clone
            } else if function.is_ident("copy") {
                MappingTransform::Copy
            } else {
                MappingTransform::Function(function)
            }
        };
        let _ = input.parse::<Token![;]>()?;

        if sources.is_empty() {
            return Err(Error::new_spanned(
                name,
                "EventCore: mappings require at least one source field",
            ));
        }

        Ok(Self {
            visibility,
            name,
            sources,
            target,
            transform,
        })
    }
}

#[cfg(feature = "experimental-modeling")]
impl Parse for MappingField {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let previous = if input.peek(syn::Ident) && input.peek2(syn::token::Paren) {
            let marker: syn::Ident = input.parse()?;
            if marker != "previous" {
                return Err(Error::new_spanned(
                    marker,
                    "EventCore: expected `previous(...)`",
                ));
            }
            let content;
            syn::parenthesized!(content in input);
            if content.peek(syn::Ident) && content.peek2(syn::token::Paren) {
                return Err(content.error("EventCore: nested `previous(...)` is not supported"));
            }
            let field: MappingField = content.parse()?;
            if !content.is_empty() {
                return Err(Error::new(
                    field.field.span(),
                    "EventCore: invalid previous field reference",
                ));
            }
            return Ok(Self {
                previous: true,
                ..field
            });
        } else {
            false
        };
        let owner = input.parse()?;
        let _ = input.parse::<Token![.]>()?;
        let field = input.parse()?;
        Ok(Self {
            owner,
            field,
            previous,
        })
    }
}

#[cfg(feature = "experimental-modeling")]
fn expand_mapping(definition: &MappingDefinition) -> syn::Result<TokenStream2> {
    let name = &definition.name;
    let visibility = &definition.visibility;
    let target_owner = &definition.target.owner;
    let index = format_ident!("__eventcore_model_index_{}", definition.target.field);
    let target_marker = quote! {
        <#target_owner as ::eventcore::model::ModelFieldAt<{ #target_owner::#index() }>>::Marker
    };
    let target_value = format_ident!("__eventcore_model_value_{}", definition.target.field);
    let target_label = format_ident!("__eventcore_model_field_{}", definition.target.field);
    let source_types: Vec<_> = definition
        .sources
        .iter()
        .map(|source| &source.owner)
        .collect();
    let source_labels: Vec<_> = definition
        .sources
        .iter()
        .map(|source| {
            let owner = &source.owner;
            let label = format_ident!("__eventcore_model_field_{}", source.field);
            quote! { #owner::#label() }
        })
        .collect();
    let temporal_sources: Vec<_> = definition
        .sources
        .iter()
        .map(|source| source.previous)
        .collect();
    let source_idents: Vec<_> = (0..definition.sources.len())
        .map(|index| format_ident!("source_{index}"))
        .collect();
    let source_values: Vec<_> = definition
        .sources
        .iter()
        .zip(&source_idents)
        .map(|(source, source_ident)| {
            let owner = &source.owner;
            let getter = format_ident!("__eventcore_model_get_{}", source.field);
            quote! { #owner::#getter(#source_ident) }
        })
        .collect();
    let call_arguments = source_values.iter();

    let transform = match &definition.transform {
        MappingTransform::Clone if source_values.len() == 1 => {
            let source = &source_values[0];
            quote! { #source.clone() }
        }
        MappingTransform::Copy if source_values.len() == 1 => {
            let source = &source_values[0];
            quote! { *#source }
        }
        MappingTransform::Function(function) => quote! { #function(#(#call_arguments),*) },
        MappingTransform::Fallible { function, error } => {
            let arguments = source_values.iter();
            let signature = mapping_signature(&source_idents, &source_types);
            return Ok(quote! {
                #visibility struct #name;

                impl #name {
                    #visibility fn apply(#signature) -> ::core::result::Result<::eventcore::model::FieldValue<#target_marker>, #error> {
                        #function(#(#arguments),*) .map(#target_owner::#target_value)
                    }
                }

                ::eventcore::__eventcore_register_model_descriptor!(
                    mapping,
                    stringify!(#name),
                    &[#(#source_labels),*],
                    #target_owner::#target_label(),
                    &[#(#temporal_sources),*],
                );
            });
        }
        MappingTransform::Clone | MappingTransform::Copy => {
            return Err(Error::new_spanned(
                name,
                "EventCore: `using clone` and `using copy` require exactly one source field",
            ));
        }
    };
    let signature = mapping_signature(&source_idents, &source_types);

    Ok(quote! {
        #visibility struct #name;

        impl #name {
            #visibility fn apply(#signature) -> ::eventcore::model::FieldValue<#target_marker> {
                #target_owner::#target_value(#transform)
            }
        }

        ::eventcore::__eventcore_register_model_descriptor!(
            mapping,
            stringify!(#name),
            &[#(#source_labels),*],
            #target_owner::#target_label(),
            &[#(#temporal_sources),*],
        );
    })
}

#[cfg(feature = "experimental-modeling")]
fn mapping_signature(source_idents: &[syn::Ident], source_types: &[&Path]) -> TokenStream2 {
    if source_idents.len() == 1 {
        let source = &source_idents[0];
        let source_type = source_types[0];
        quote! { #source: &#source_type }
    } else {
        quote! { (#(#source_idents),*): (#(&#source_types),*) }
    }
}
