//! Fields of type `HasOneAttached` and `HasManyAttached`.

use crate::attributes as attr;
use crate::model::{Field, Kind, Model};
use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Result, Type};

pub struct Attachment {
    is_many: bool,
    service: Option<String>,
    dependent: Dependent,
}

enum Dependent {
    PurgeLater,
    Purge,
    Nothing,
}

/// Whether a field is for many files, if it is for files at all.
fn field_type(ty: &Type) -> Option<bool> {
    let Type::Path(path) = ty else { return None };
    match path.path.segments.last()?.ident.to_string().as_str() {
        "HasOneAttached" => Some(false),
        "HasManyAttached" => Some(true),
        _ => None,
    }
}

impl Attachment {
    pub fn parse(field: &syn::Field) -> Result<Option<Attachment>> {
        let options = field.attrs.iter().find(|a| a.path().is_ident("has_one_attached") || a.path().is_ident("has_many_attached"));
        let Some(is_many) = field_type(&field.ty) else {
            return match options {
                Some(options) => attr::error(options.span(), "this attribute is for a field of type HasOneAttached or HasManyAttached"),
                None => Ok(None),
            };
        };
        let mut attachment = Attachment { is_many, service: None, dependent: Dependent::PurgeLater };
        let Some(options) = options else { return Ok(Some(attachment)) };
        if options.path().is_ident("has_many_attached") != is_many {
            let name = if is_many { "has_many_attached" } else { "has_one_attached" };
            return attr::error(options.span(), format!("use #[{name}(...)] for this field"));
        }
        attr::attribute(options, |meta| {
            match attr::name(&meta).as_str() {
                "service" => attachment.service = Some(attr::string(&meta)?),
                "dependent" => {
                    attachment.dependent = match attr::string(&meta)?.as_str() {
                        "purge_later" => Dependent::PurgeLater,
                        "purge" => Dependent::Purge,
                        "none" => Dependent::Nothing,
                        _ => return Err(meta.error("expected \"purge_later\", \"purge\" or \"none\"")),
                    }
                }
                _ => return Err(attr::unknown(&meta, "service or dependent")),
            }
            Ok(())
        })?;
        Ok(Some(attachment))
    }

    fn definition(&self, field: &Field) -> TokenStream {
        let (name, is_many, service) = (&field.name, self.is_many, attr::option(&self.service));
        let is_counted = field.validations.iter().any(|group| group.is_about_all_files());
        let dependent = match self.dependent {
            Dependent::PurgeLater => quote!(PurgeLater),
            Dependent::Purge => quote!(Purge),
            Dependent::Nothing => quote!(Nothing),
        };
        quote! {
            ::noolara::storage::AttachmentOptions {
                name: #name, is_many: #is_many, service: #service, dependent: ::noolara::storage::Dependent::#dependent, is_counted: #is_counted,
            }
        }
    }
}

pub struct Expansion {
    pub schema: TokenStream,
    pub assign: TokenStream,
    pub methods: TokenStream,
}

pub fn expand(model: &Model) -> Expansion {
    let fields: Vec<(&Field, &Attachment)> = model
        .fields
        .iter()
        .filter_map(|field| match &field.kind {
            Kind::Attachment(attachment) => Some((field, attachment)),
            _ => None,
        })
        .collect();
    let mut expansion = Expansion { schema: TokenStream::new(), assign: TokenStream::new(), methods: TokenStream::new() };
    if fields.is_empty() {
        return expansion;
    }
    let definitions = fields.iter().map(|(field, attachment)| attachment.definition(field));
    let idents: Vec<_> = fields.iter().map(|(field, _)| &field.ident).collect();
    let dynamic = quote!(dyn ::noolara::storage::AttachedField);
    expansion.schema = quote! {
        fn attachments() -> &'static [::noolara::storage::AttachmentOptions] {
            const ATTACHMENTS: &[::noolara::storage::AttachmentOptions] = &[#(#definitions),*];
            ATTACHMENTS
        }

        fn attached(&self) -> ::std::vec::Vec<&#dynamic> {
            ::std::vec![#(&self.#idents),*]
        }

        fn attached_mut(&mut self) -> ::std::vec::Vec<&mut #dynamic> {
            ::std::vec![#(&mut self.#idents),*]
        }
    };
    for (index, (field, attachment)) in fields.into_iter().enumerate() {
        let (ident, vis, name) = (&field.ident, &field.vis, &field.name);
        if !field.protected {
            expansion.assign.extend(quote!(#name => ::noolara::storage::AttachedField::assign(&mut self.#ident, param)?,));
        }
        let files = quote!(::noolara::storage::attached(self, db, #index).await);
        let (doc, result, files) = if attachment.is_many {
            let doc = format!("The files `{name}`, from the database unless they are loaded.");
            (doc, quote!(::std::vec::Vec<::noolara::storage::Attachment>), files)
        } else {
            let doc = format!("The file `{name}`, from the database unless it is loaded.");
            let file = quote!(::core::result::Result::Ok(#files?.into_iter().next()));
            (doc, quote!(::core::option::Option<::noolara::storage::Attachment>), file)
        };
        expansion.methods.extend(quote! {
            #[doc = #doc]
            #vis async fn #ident(&self, db: &::noolara::record::Db) -> ::noolara::Result<#result> {
                #files
            }
        });
    }
    expansion
}
