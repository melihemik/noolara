//! `#[derive(Polymorphic)]`: an enum of several models.

use crate::attributes as attr;
use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, GenericArgument, Ident, PathArguments, Result, Type};

/// `Message(Message)`, or `Message(Box<Message>)`
struct Variant {
    ident: Ident,
    model: Type,
    is_boxed: bool,
}

/// What is in a `Box`.
fn boxed(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last().filter(|last| last.ident == "Box")?;
    let PathArguments::AngleBracketed(arguments) = &last.arguments else { return None };
    match arguments.args.first()? {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    }
}

impl Variant {
    fn parse(variant: &syn::Variant) -> Result<Variant> {
        let ident = variant.ident.clone();
        match &variant.fields {
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                let ty = &fields.unnamed[0].ty;
                Ok(Variant { ident, model: boxed(ty).unwrap_or(ty).clone(), is_boxed: boxed(ty).is_some() })
            }
            _ => attr::error(variant.span(), format!("a variant holds a record of one model: `{ident}({ident})`")),
        }
    }
}

fn parse(input: &DeriveInput) -> Result<Vec<Variant>> {
    if !input.generics.params.is_empty() {
        return attr::error(input.generics.span(), "an enum of models can't be generic");
    }
    let Data::Enum(data) = &input.data else {
        return attr::error(
            input.ident.span(),
            "only an enum can be one of several models: `enum Commentable { Post(Post), Photo(Photo) }`",
        );
    };
    let variants = data.variants.iter().map(Variant::parse).collect::<Result<Vec<_>>>()?;
    if variants.is_empty() {
        return attr::error(input.ident.span(), "there has to be at least one model");
    }
    for (i, variant) in variants.iter().enumerate() {
        if variants[..i].iter().any(|earlier| earlier.model == variant.model) {
            return attr::error(variant.ident.span(), "there is another variant with this model");
        }
    }
    Ok(variants)
}

pub fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let variants = parse(input)?;
    let a = quote!(::noolara::record::associations);
    let ident = &input.ident;
    let (idents, models): (Vec<_>, Vec<_>) = variants.iter().map(|variant| (&variant.ident, &variant.model)).unzip();
    let new = variants.iter().map(|variant| match variant.is_boxed {
        true => quote!(::std::boxed::Box::new(record)),
        false => quote!(record),
    });
    let (shared, mutable): (Vec<_>, Vec<_>) = variants
        .iter()
        .map(|variant| match variant.is_boxed {
            true => (quote!(&**record), quote!(&mut **record)),
            false => (quote!(record), quote!(record)),
        })
        .unzip();
    Ok(quote! {
        #(
            #[automatically_derived]
            impl ::core::convert::From<#models> for #ident {
                fn from(record: #models) -> Self {
                    #ident::#idents(#new)
                }
            }
        )*

        #[automatically_derived]
        impl #a::AnyModel for #ident {
            const MODELS: &'static [#a::Variant<Self>] = &[#(#a::Variant::of::<#models>()),*];
            const ARE_ALL: bool = true;

            fn record(&self) -> &dyn #a::AnyRecord {
                match self {
                    #(#ident::#idents(record) => #shared,)*
                }
            }

            fn record_mut(&mut self) -> &mut dyn #a::AnyRecord {
                match self {
                    #(#ident::#idents(record) => #mutable,)*
                }
            }
        }

        #[automatically_derived]
        impl #a::Polymorphic for #ident {}

        // Generic, so that the models need a `Default` only if somebody makes new records this way.
        #[automatically_derived]
        impl<__D> #a::Build<__D> for #ident
        where
            #(#models: #a::Fresh<__D>,)*
        {
            fn build(model: ::core::option::Option<&str>) -> ::core::option::Option<Self> {
                #(
                    if model == ::core::option::Option::Some(<#models as ::noolara::record::ModelSchema>::model_name()) {
                        return ::core::option::Option::Some(::core::convert::From::from(<#models as #a::Fresh<__D>>::fresh()));
                    }
                )*
                ::core::option::Option::None
            }
        }

        #[automatically_derived]
        impl ::noolara::controller::CacheKey for #ident {
            fn to_cache_key(&self) -> ::std::string::String {
                #a::AnyRecord::cache_key(#a::AnyModel::record(self))
            }

            fn changed_at(&self) -> ::std::option::Option<::noolara::chrono::DateTime<::noolara::chrono::Utc>> {
                #a::AnyRecord::changed_at(#a::AnyModel::record(self))
            }
        }
    })
}
