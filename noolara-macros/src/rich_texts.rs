//! Fields of type `HasRichText`.

use crate::attachments::Expansion;
use crate::model::{Field, Kind, Model};
use proc_macro2::TokenStream;
use quote::quote;
use syn::Type;

pub fn is_rich_text(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    path.path.segments.last().is_some_and(|segment| segment.ident == "HasRichText")
}

fn definition(field: &Field) -> TokenStream {
    let (name, is_encrypted, is_validated) = (&field.name, field.encrypted.is_some(), !field.validations.is_empty());
    quote!(::noolara::rich_text::RichTextOptions { name: #name, is_encrypted: #is_encrypted, is_validated: #is_validated })
}

pub fn expand(model: &Model) -> Expansion {
    let fields: Vec<&Field> = model.fields.iter().filter(|field| matches!(field.kind, Kind::RichText)).collect();
    let mut expansion = Expansion::default();
    if fields.is_empty() {
        return expansion;
    }
    let definitions = fields.iter().map(|field| definition(field));
    let idents: Vec<_> = fields.iter().map(|field| &field.ident).collect();
    let field_type = quote!(::noolara::rich_text::HasRichText);
    expansion.schema = quote! {
        fn rich_text_options() -> &'static [::noolara::rich_text::RichTextOptions] {
            const TEXTS: &[::noolara::rich_text::RichTextOptions] = &[#(#definitions),*];
            TEXTS
        }

        fn rich_texts(&self) -> ::std::vec::Vec<&#field_type> {
            ::std::vec![#(&self.#idents),*]
        }

        fn rich_texts_mut(&mut self) -> ::std::vec::Vec<&mut #field_type> {
            ::std::vec![#(&mut self.#idents),*]
        }
    };
    for (index, field) in fields.into_iter().enumerate() {
        let (ident, vis, name) = (&field.ident, &field.vis, &field.name);
        if !field.protected {
            expansion.assign.extend(quote!(#name => self.#ident.assign(param)?,));
        }
        let doc = format!("The text `{name}`, from the database unless it is loaded.");
        expansion.methods.extend(quote! {
            #[doc = #doc]
            #vis async fn #ident(&self, db: &::noolara::record::Db) -> ::noolara::Result<::noolara::rich_text::RichText> {
                ::noolara::rich_text::text_of(self, db, #index).await
            }
        });
    }
    expansion
}
