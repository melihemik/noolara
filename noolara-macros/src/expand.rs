//! The implementation of `ModelSchema`.

use crate::model::{Field, Kind, Model};
use crate::{associations, attachments, rich_texts};
use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::Result;
use syn::spanned::Spanned;

/// Columns the framework writes; not to be assigned from request parameters.
const PROTECTED: [&str; 5] = ["created_at", "updated_at", "created_on", "updated_on", "password_digest"];
const TIMESTAMPS: [&str; 4] = ["created_at", "created_on", "updated_at", "updated_on"];

pub fn expand(model: &Model) -> Result<TokenStream> {
    let associations = associations::expand(model);
    let attachments = attachments::expand(model);
    let rich_texts = rich_texts::expand(model);
    let identity = identity(model);
    let attributes = attributes(model);
    let assignment = assignment(model, [associations.assign, attachments.assign, rich_texts.assign].into_iter().collect());
    let normalization = normalization(model, associations.normalize);
    let validations = validations(model)?;
    let automatic = automatic(model);
    let passwords = passwords(model);
    let secure_password = secure_password(model);
    let check_key = check_key(model);
    let methods = methods(model, [associations.methods, attachments.methods, rich_texts.methods].into_iter().collect());
    let (associations, attachments, rich_texts) = (associations.schema, attachments.schema, rich_texts.schema);
    let ident = &model.ident;
    Ok(quote! {
        #[automatically_derived]
        impl ::noolara::record::ModelSchema for #ident {
            #identity
            #attributes
            #assignment
            #normalization
            #validations
            #automatic
            #passwords
            #associations
            #attachments
            #rich_texts
        }

        #[automatically_derived]
        impl ::noolara::controller::CacheKey for #ident {
            fn to_cache_key(&self) -> ::std::string::String {
                ::noolara::record::cache_key(self)
            }

            fn changed_at(&self) -> ::std::option::Option<::noolara::chrono::DateTime<::noolara::chrono::Utc>> {
                ::noolara::record::changed_at(self)
            }
        }
        #check_key
        #secure_password
        #methods
    })
}

fn identity(model: &Model) -> TokenStream {
    let (name, stored_name) = (&model.name, model.stored_name());
    let (key, key_type, key_column) = (&model.key.ident, &model.key.ty, &model.key.column);
    let field = quote!(<#key_type as ::noolara::record::KeyField>);
    let key_parts = model.key_parts();
    // Several columns are those of other fields.
    let columns = std::iter::once(key_column).filter(|_| key_parts.is_empty()).chain(model.columns().map(|f| &f.column));
    let reset_key = (!key_parts.is_empty()).then(|| {
        let defaults = key_parts.iter().map(|f| {
            let ident = &f.ident;
            quote_spanned!(f.ty.span()=> self.#ident = ::core::default::Default::default();)
        });
        quote! {
            fn reset_key(&mut self) {
                self.#key = ::core::default::Default::default();
                #(#defaults)*
            }
        }
    });
    let once = |value: TokenStream| {
        quote!({
            static ONCE: ::std::sync::OnceLock<::std::string::String> = ::std::sync::OnceLock::new();
            ONCE.get_or_init(|| #value)
        })
    };
    let table = match (&model.table, &model.namespace) {
        (Some(table), _) => quote!(#table),
        (None, None) => once(quote!(::noolara::support::inflector::tableize(#name))),
        (None, Some(namespace)) => {
            let prefix = namespace.replace('/', "_") + "_";
            once(quote!(::std::string::String::from(#prefix) + &::noolara::support::inflector::tableize(#name)))
        }
    };
    let namespace = match (&model.namespace, stored_name.rsplit_once("::")) {
        (Some(namespace), _) => Some(quote!(#namespace)),
        (None, Some((module, _))) => Some(once(quote!(::noolara::support::underscore(#module)))),
        (None, None) => None,
    };
    let namespace = namespace.map(|namespace| {
        quote! {
            fn namespace() -> ::core::option::Option<&'static str> {
                ::core::option::Option::Some(#namespace)
            }
        }
    });
    let param_key = match (&model.param_key, &model.alias) {
        (Some(param_key), _) => Some(quote!(::std::string::String::from(#param_key))),
        (None, Some(_)) => Some(quote!(::noolara::support::underscore(#name))),
        (None, None) => None,
    };
    let param_key = param_key.map(|param_key| quote!(fn param_key() -> ::std::string::String { #param_key }));
    let inheritance = model.inheritance.as_ref().map(|(column, name)| {
        quote! {
            fn inheritance() -> ::core::option::Option<(&'static str, &'static str)> {
                ::core::option::Option::Some((#column, #name))
            }
        }
    });
    let readonly: Vec<&String> = model.columns().filter(|f| f.readonly || model.is_counter(f)).map(|f| &f.column).collect();
    let readonly = (!readonly.is_empty()).then(|| quote!(fn readonly_columns() -> &'static [&'static str] { &[#(#readonly),*] }));
    let encrypted: Vec<TokenStream> = model
        .columns()
        .filter_map(|f| {
            let (column, is_deterministic) = (&f.column, f.encrypted?);
            Some(quote!((#column, #is_deterministic)))
        })
        .collect();
    let encrypted =
        (!encrypted.is_empty()).then(|| quote!(fn encrypted_columns() -> &'static [(&'static str, bool)] { &[#(#encrypted),*] }));
    quote! {
        type Key = #field::Key;

        fn model_name() -> &'static str { #stored_name }
        fn table_name() -> &'static str { #table }
        fn primary_key() -> &'static str { #key_column }
        fn column_names() -> &'static [&'static str] { &[#(#columns),*] }
        #namespace
        #param_key
        #inheritance
        #readonly
        #encrypted

        fn id(&self) -> ::core::option::Option<Self::Key> { #field::key(&self.#key) }
        fn set_id(&mut self, id: ::core::option::Option<Self::Key>) { #field::set_key(&mut self.#key, id) }
        fn history(&self) -> ::core::option::Option<&::noolara::record::key::History> { #field::history(&self.#key) }
        fn history_mut(&mut self) -> ::core::option::Option<&mut ::noolara::record::key::History> {
            #field::history_mut(&mut self.#key)
        }
        #reset_key
    }
}

/// Whether the key has a value for each of its columns, checked by the compiler.
fn check_key(model: &Model) -> TokenStream {
    let (key_type, columns) = (&model.key.ty, model.key_parts().len().max(1));
    let message = match columns {
        1 => "a key of several columns needs their names: #[model(primary_key = \"store_id, sku\")]".to_string(),
        _ => format!("the type of the key doesn't have as many values as `{}` has columns", model.key.column),
    };
    quote_spanned! {key_type.span()=>
        const _: () = ::core::assert!(
            <<#key_type as ::noolara::record::KeyField>::Key as ::noolara::record::FromValue>::PARTS == #columns,
            #message
        );
    }
}

fn attributes(model: &Model) -> TokenStream {
    let (key, key_column) = (&model.key.ident, &model.key.column);
    let fields: Vec<&Field> = model.columns().collect();
    let idents: Vec<_> = fields.iter().map(|f| &f.ident).collect();
    let columns: Vec<_> = fields.iter().map(|f| &f.column).collect();
    let types: Vec<_> = fields.iter().map(|f| &f.ty).collect();
    let set_key_parts = (!model.key_parts().is_empty()).then(|| {
        quote! {
            ::noolara::record::columns::set_attribute(self, column, ::core::clone::Clone::clone(&value))?;
        }
    });
    // The key keeps a copy of the row, so it goes before the values are moved out.
    let others = model.fields.iter().map(|f| {
        let (ident, column) = (&f.ident, &f.column);
        if f.is_column() {
            quote!(#ident: row.take(#column)?)
        } else if f.is_virtual() {
            quote!(#ident: row.take_or_default(#column)?)
        } else if matches!(f.kind, Kind::Attachment(_)) {
            quote!(#ident: ::noolara::storage::AttachedField::unloaded())
        } else if matches!(f.kind, Kind::RichText) {
            quote!(#ident: ::noolara::rich_text::HasRichText::unloaded())
        } else {
            quote!(#ident: ::core::default::Default::default())
        }
    });
    quote! {
        fn attributes(&self) -> ::std::vec::Vec<(&'static str, ::noolara::record::Value)> {
            ::std::vec![#((#columns, ::noolara::record::ToValue::to_value(&self.#idents))),*]
        }

        fn attribute(&self, column: &str) -> ::core::option::Option<::noolara::record::Value> {
            ::core::option::Option::Some(match column {
                #key_column => ::noolara::record::ModelSchema::id_value(self),
                #(#columns => ::noolara::record::ToValue::to_value(&self.#idents),)*
                _ => return ::noolara::record::columns::attribute(self, column),
            })
        }

        fn set_attribute(&mut self, column: &str, value: ::noolara::record::Value) -> ::noolara::Result<bool> {
            match column {
                #key_column => {
                    #set_key_parts
                    ::noolara::record::ModelSchema::set_id(self, ::noolara::record::FromValue::from_value(value)?)
                }
                #(#columns => self.#idents = ::noolara::record::FromValue::from_value(value)?,)*
                _ => return ::noolara::record::columns::set_attribute(self, column, value),
            }
            ::core::result::Result::Ok(true)
        }

        fn cast(column: &str, value: ::noolara::record::Value, is_param: bool) -> ::noolara::Result<::noolara::record::Value> {
            fn cast<T: ::noolara::record::FromValue + ::noolara::record::ToValue>(
                value: ::noolara::record::Value,
                is_param: bool,
            ) -> ::noolara::Result<::noolara::record::Value> {
                ::core::result::Result::Ok(if is_param { T::from_param(value)? } else { T::from_value(value)? }.to_value())
            }
            match column {
                #key_column => cast::<::core::option::Option<Self::Key>>(value, is_param),
                #(#columns => cast::<#types>(value, is_param),)*
                _ => ::noolara::record::columns::cast::<Self>(column, value, is_param),
            }
        }

        #[allow(unused_mut)]
        fn from_row(mut row: ::noolara::record::Row) -> ::noolara::Result<Self> {
            ::core::result::Result::Ok(Self {
                #key: ::noolara::record::KeyField::load(#key_column, &row)?,
                #(#others,)*
            })
        }
    }
}

fn assignment(model: &Model, others: TokenStream) -> TokenStream {
    let is_protected = |f: &Field| {
        PROTECTED.contains(&f.column.as_str())
            || model.inheritance.as_ref().is_some_and(|(column, _)| *column == f.column)
            || model.is_counter(f)
    };
    let assignable = model.fields.iter().filter(|f| (f.is_virtual() || f.is_column() && !is_protected(f)) && !f.protected);
    let arms = assignable.map(|f| {
        let (name, ident) = (&f.name, &f.ident);
        quote!(#name => self.#ident = ::noolara::record::value::cast_param(#name, param)?,)
    });
    // Without a field to keep it in, the password is hashed at once. An empty field of a form
    // stands for the password there is.
    let password = (model.column("password_digest").is_some() && model.passwords().all(|(f, _)| f.name != "password")).then(|| {
        quote! {
            "password" => {
                if let ::core::option::Option::Some(password) = param.as_str().filter(|password| !password.is_empty()) {
                    ::noolara::record::HasSecurePassword::set_password(self, password)?;
                }
            }
        }
    });
    quote! {
        #[allow(unused_variables, unreachable_code)]
        fn assign_attribute(&mut self, name: &str, param: ::noolara::http::Param<'_>) -> ::noolara::Result<bool> {
            match name {
                #(#arms)*
                #password
                #others
                _ => return ::core::result::Result::Ok(false),
            }
            ::core::result::Result::Ok(true)
        }
    }
}

fn normalization(model: &Model, parents: TokenStream) -> TokenStream {
    let normalized: Vec<&Field> = model.fields.iter().filter(|f| f.is_normalized()).collect();
    if normalized.is_empty() && parents.is_empty() {
        return TokenStream::new();
    }
    let steps = |f: &Field, target: TokenStream| {
        let changes = &f.normalizers;
        let blank = f.blank_to_none.then(|| quote!(::noolara::record::model::blank_to_none(#target);));
        quote! {
            #(::noolara::record::model::normalize_text(#target, #changes);)*
            #blank
        }
    };
    let fields = normalized.iter().map(|f| {
        let ident = &f.ident;
        steps(f, quote!(&mut self.#ident))
    });
    let values = normalized.iter().filter(|f| f.is_column()).map(|f| {
        let (column, ty, steps) = (&f.column, &f.ty, steps(f, quote!(&mut field)));
        quote! {
            #column => {
                let mut field = <#ty as ::noolara::record::FromValue>::from_value(value)?;
                #steps
                ::core::result::Result::Ok(::noolara::record::ToValue::to_value(&field))
            }
        }
    });
    quote! {
        fn normalize(&mut self) {
            #(#fields)*
            #parents
        }

        fn normalize_value(column: &str, value: ::noolara::record::Value) -> ::noolara::Result<::noolara::record::Value> {
            match column {
                #(#values)*
                _ => ::core::result::Result::Ok(value),
            }
        }
    }
}

fn validations(model: &Model) -> Result<TokenStream> {
    let (mut checks, mut uniqueness) = (TokenStream::new(), TokenStream::new());
    for field in std::iter::once(&model.key).chain(&model.fields) {
        for group in &field.validations {
            checks.extend(group.checks(model, field)?);
            uniqueness.extend(group.uniqueness(model, field)?);
        }
    }
    let checks =
        (!checks.is_empty()).then(|| quote!(fn run_declared_validations(&self, errors: &mut ::noolara::record::Errors) { #checks }));
    let uniqueness = (!uniqueness.is_empty()).then(|| {
        quote! {
            #[allow(unused_variables, clippy::vec_init_then_push)]
            fn uniqueness_rules(&self, context: &str) -> ::std::vec::Vec<::noolara::record::UniquenessRule> {
                let mut rules = ::std::vec::Vec::new();
                #uniqueness
                rules
            }
        }
    });
    Ok(quote!(#checks #uniqueness))
}

/// Timestamps and secure tokens.
fn automatic(model: &Model) -> TokenStream {
    let stamps: Vec<TokenStream> = model
        .columns()
        .filter(|f| TIMESTAMPS.contains(&f.column.as_str()))
        .map(|f| {
            let (column, ident) = (&f.column, &f.ident);
            quote!((#column, &mut self.#ident as &mut dyn ::noolara::record::model::TimestampField))
        })
        .collect();
    let stamps = (!stamps.is_empty()).then(|| {
        quote! {
            fn timestamps(&mut self) -> ::std::vec::Vec<(&'static str, &mut dyn ::noolara::record::model::TimestampField)> {
                ::std::vec![#(#stamps),*]
            }
        }
    });
    let tokens: Vec<TokenStream> = tokens(model)
        .map(|(f, length)| {
            let (ident, token) = (&f.ident, new_token(f, length));
            quote! {
                if ::noolara::record::model::TextField::text(&self.#ident).is_none_or(str::is_empty) {
                    #token
                    ::noolara::record::model::TextField::set_text(&mut self.#ident, token);
                }
            }
        })
        .collect();
    let tokens = (!tokens.is_empty()).then(|| {
        quote! {
            fn generate_tokens(&mut self) {
                #(#tokens)*
            }
        }
    });
    quote!(#stamps #tokens)
}

/// `let mut token = ..;`, the way that the field would have it.
fn new_token(field: &Field, length: usize) -> TokenStream {
    let changes = &field.normalizers;
    quote! {
        #[allow(unused_mut)]
        let mut token = ::noolara::support::secure_random_base58(#length);
        #(::noolara::record::model::normalize_text(&mut token, #changes);)*
    }
}

fn tokens(model: &Model) -> impl Iterator<Item = (&Field, usize)> {
    model.fields.iter().filter_map(|f| f.secure_token.map(|length| (f, length)))
}

/// The virtual attributes whose digests are stored.
fn passwords(model: &Model) -> Option<TokenStream> {
    let passwords: Vec<TokenStream> = model
        .passwords()
        .map(|(password, digest)| {
            let (ident, column) = (&password.ident, &digest.column);
            quote!((::noolara::record::model::TextField::text(&self.#ident), #column))
        })
        .collect();
    (!passwords.is_empty()).then(|| {
        quote! {
            fn passwords(&self) -> ::std::vec::Vec<(&str, &'static str)> {
                let all = [#(#passwords),*];
                all.into_iter().filter_map(|(password, column)| password.filter(|p| !p.is_empty()).map(|p| (p, column))).collect()
            }
        }
    })
}

fn secure_password(model: &Model) -> Option<TokenStream> {
    let digest = &model.column("password_digest")?.ident;
    let ident = &model.ident;
    Some(quote! {
        #[automatically_derived]
        impl ::noolara::record::HasSecurePassword for #ident {
            fn password_digest(&self) -> ::core::option::Option<&str> {
                ::noolara::record::model::TextField::text(&self.#digest)
            }
            fn set_password_digest(&mut self, digest: ::std::string::String) {
                ::noolara::record::model::TextField::set_text(&mut self.#digest, digest)
            }
        }
    })
}

/// The model's own methods: associations, attachments and `regenerate_<token>`.
fn methods(model: &Model, others: TokenStream) -> TokenStream {
    let regenerate = tokens(model).map(|(f, length)| {
        let (vis, column, method, token) = (&f.vis, &f.column, format_ident!("regenerate_{}", f.name), new_token(f, length));
        let doc = format!("Replace `{}` by a new random value, and save that.", f.name);
        quote! {
            #[doc = #doc]
            #vis async fn #method(&mut self, db: &::noolara::record::Db) -> ::noolara::Result<()> {
                #token
                ::noolara::record::Record::update_column(self, db, #column, token).await
            }
        }
    });
    let methods: TokenStream = regenerate.chain([others]).collect();
    if methods.is_empty() {
        return methods;
    }
    let ident = &model.ident;
    quote! {
        #[automatically_derived]
        #[allow(dead_code)]
        impl #ident { #methods }
    }
}
