//! `BelongsTo`, `HasOne` and `HasMany` fields.

use crate::attributes as attr;
use crate::model::{Field, Model};
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{GenericArgument, PathArguments, Result, Type};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    BelongsTo,
    HasOne,
    HasMany,
}

/// An association: its other model and the options of its attribute.
pub struct Association {
    kind: Kind,
    target: Type,
    foreign_key: Option<String>,
    /// `belongs_to` only: whether there has to be a parent. By default, the type of the foreign
    /// key decides.
    required: Option<bool>,
    counter_cache: Option<String>,
    touch: Option<String>,
    dependent: Option<&'static str>,
    /// `belongs_to` only: whether the parent can be of several models.
    is_polymorphic: bool,
    /// The name of the polymorphic `belongs_to` on the other side.
    counterpart: Option<String>,
    foreign_type: Option<String>,
    through: Option<String>,
    source: Option<String>,
    scope: Option<syn::Expr>,
    nested: Option<Nested>,
    join_table: Option<JoinTable>,
}

#[derive(Default)]
struct Nested {
    allow_destroy: bool,
    reject_blank: bool,
}

#[derive(Default)]
struct JoinTable {
    name: Option<String>,
    target_key: Option<String>,
}

/// `HasMany<Comment>`, whatever path it is written with.
fn field_type(ty: &Type) -> Option<(Kind, Type)> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last()?;
    let kind = match last.ident.to_string().as_str() {
        "BelongsTo" => Kind::BelongsTo,
        "HasOne" => Kind::HasOne,
        "HasMany" => Kind::HasMany,
        _ => return None,
    };
    let PathArguments::AngleBracketed(arguments) = &last.arguments else { return None };
    match arguments.args.first()? {
        GenericArgument::Type(target) => Some((kind, target.clone())),
        _ => None,
    }
}

impl Association {
    pub fn parse(field: &syn::Field) -> Result<Option<Association>> {
        let attribute = field
            .attrs
            .iter()
            .find(|a| ["belongs_to", "has_one", "has_many", "has_and_belongs_to_many"].iter().any(|name| a.path().is_ident(name)));
        let Some((kind, target)) = field_type(&field.ty) else {
            return match attribute {
                Some(a) => attr::error(a.span(), "this attribute is for a field of type BelongsTo<T>, HasOne<T> or HasMany<T>"),
                None => Ok(None),
            };
        };
        let mut association = Association {
            kind,
            target,
            foreign_key: None,
            required: None,
            counter_cache: None,
            touch: None,
            dependent: None,
            is_polymorphic: false,
            counterpart: None,
            foreign_type: None,
            through: None,
            source: None,
            scope: None,
            nested: None,
            join_table: None,
        };
        if let Some(attribute) = attribute {
            association.parse_options(attribute)?;
        }
        Ok(Some(association))
    }

    fn parse_options(&mut self, attribute: &syn::Attribute) -> Result<()> {
        let kind = attribute.path().get_ident().map(ToString::to_string).unwrap_or_default();
        let fits = match kind.as_str() {
            "belongs_to" => self.kind == Kind::BelongsTo,
            "has_one" => self.kind == Kind::HasOne,
            _ => self.kind == Kind::HasMany,
        };
        if !fits {
            let ty = match self.kind {
                Kind::BelongsTo => "#[belongs_to(...)] for a BelongsTo<T>",
                Kind::HasOne => "#[has_one(...)] for a HasOne<T>",
                Kind::HasMany => "#[has_many(...)] for a HasMany<T>",
            };
            return attr::error(attribute.span(), format!("use {ty}"));
        }
        if kind == "has_and_belongs_to_many" {
            let mut join_table = JoinTable::default();
            attr::attribute(attribute, |meta| {
                match attr::name(&meta).as_str() {
                    "join_table" => join_table.name = Some(attr::string(&meta)?),
                    "foreign_key" => self.foreign_key = Some(attr::columns(&meta)?),
                    "association_foreign_key" => join_table.target_key = Some(attr::columns(&meta)?),
                    "scope" => self.scope = Some(meta.value()?.parse()?),
                    _ => return Err(attr::unknown(&meta, "join_table, foreign_key, association_foreign_key or scope")),
                }
                Ok(())
            })?;
            self.join_table = Some(join_table);
            return Ok(());
        }
        let kind = self.kind;
        attr::attribute(attribute, |meta| {
            match (attr::name(&meta).as_str(), kind) {
                ("foreign_key", _) => self.foreign_key = Some(attr::columns(&meta)?),
                ("foreign_type", _) => self.foreign_type = Some(attr::string(&meta)?),
                ("polymorphic", Kind::BelongsTo) => self.is_polymorphic = true,
                ("optional", Kind::BelongsTo) => self.required = Some(false),
                ("required", Kind::BelongsTo) => self.required = Some(true),
                ("counter_cache", Kind::BelongsTo) => self.counter_cache = Some(attr::optional_string(&meta)?.unwrap_or_default()),
                ("touch", Kind::BelongsTo | Kind::HasOne) => self.touch = Some(attr::optional_string(&meta)?.unwrap_or_default()),
                ("dependent", _) => self.dependent = Some(self.parse_dependent(&meta)?),
                ("nested", _) => self.nested = Some(self.parse_nested(&meta)?),
                (_, Kind::BelongsTo) => {
                    let known = "foreign_key, optional, required, polymorphic, foreign_type, counter_cache, touch, dependent or nested";
                    return Err(attr::unknown(&meta, known));
                }
                ("as", _) => self.counterpart = Some(attr::string(&meta)?),
                ("through", _) => self.through = Some(attr::string(&meta)?),
                ("source", _) => self.source = Some(attr::string(&meta)?),
                ("scope", _) => self.scope = Some(meta.value()?.parse()?),
                (_, Kind::HasOne) => {
                    let known = "foreign_key, dependent, touch, as, foreign_type, through, source, scope or nested";
                    return Err(attr::unknown(&meta, known));
                }
                (_, Kind::HasMany) => {
                    let known = "foreign_key, dependent, as, foreign_type, through, source, scope or nested";
                    return Err(attr::unknown(&meta, known));
                }
            }
            Ok(())
        })?;
        if self.foreign_type.is_some() && !self.is_polymorphic && self.counterpart.is_none() {
            let other = if kind == Kind::BelongsTo { "polymorphic" } else { "as" };
            return attr::error(attribute.span(), format!("`foreign_type` goes together with `{other}`"));
        }
        if self.through.is_some() && (self.counterpart.is_some() || self.foreign_key.is_some()) {
            return attr::error(attribute.span(), "with `through`, the keys are those of the association it goes through");
        }
        if self.source.is_some() && self.through.is_none() {
            return attr::error(attribute.span(), "`source` goes together with `through`");
        }
        Ok(())
    }

    fn parse_dependent(&self, meta: &ParseNestedMeta) -> Result<&'static str> {
        Ok(match (attr::string(meta)?.as_str(), self.kind) {
            ("destroy", _) => "Destroy",
            ("delete", Kind::BelongsTo) | ("delete_all", Kind::HasOne | Kind::HasMany) => "DeleteAll",
            (_, Kind::BelongsTo) => return Err(meta.error("expected \"destroy\" or \"delete\"")),
            ("nullify", _) => "Nullify",
            ("restrict" | "restrict_with_error", _) => "Restrict",
            _ => return Err(meta.error("expected \"destroy\", \"delete_all\", \"nullify\" or \"restrict\"")),
        })
    }

    fn parse_nested(&self, meta: &ParseNestedMeta) -> Result<Nested> {
        let mut nested = Nested::default();
        attr::options(meta, |meta| {
            match (attr::name(&meta).as_str(), self.kind) {
                ("reject_blank", _) => nested.reject_blank = true,
                (_, Kind::BelongsTo) => return Err(attr::unknown(&meta, "reject_blank")),
                ("allow_destroy", _) => nested.allow_destroy = true,
                _ => return Err(attr::unknown(&meta, "allow_destroy or reject_blank")),
            }
            Ok(())
        })?;
        Ok(nested)
    }

    pub fn is_many(&self) -> bool {
        self.kind == Kind::HasMany
    }

    /// There is no conventional name for the columns that refer to a key of several.
    pub fn check_keys(&self, model: &Model, field: &Field) -> Result<()> {
        let is_known = self.kind == Kind::BelongsTo || self.foreign_key.is_some() || self.through.is_some() || self.counterpart.is_some();
        if is_known || model.key_parts().is_empty() {
            return Ok(());
        }
        let message = format!(
            "`{}` needs a `foreign_key = \"…\"`: the columns over there that are the same as `{}` here, in this order",
            field.name, model.key.column
        );
        attr::error(field.ident.span(), message)
    }

    /// The column of this model that refers to the parent, or a list of them.
    pub fn parent_key(&self, field: &Field) -> Option<String> {
        (self.kind == Kind::BelongsTo).then(|| self.foreign_key.clone().unwrap_or_else(|| format!("{}_id", field.name)))
    }

    /// The column of this model with the name of the parent's model.
    pub fn parent_type(&self, field: &Field) -> Option<String> {
        self.is_polymorphic.then(|| self.foreign_type.clone().unwrap_or_else(|| format!("{}_type", field.name)))
    }

    /// The type column, whichever side it's on.
    fn type_column(&self, field: &Field) -> Option<String> {
        let of_child = |name: &String| self.foreign_type.clone().unwrap_or_else(|| format!("{name}_type"));
        self.parent_type(field).or_else(|| self.counterpart.as_ref().map(of_child))
    }

    fn is_required(&self, model: &Model, field: &Field) -> bool {
        self.required.unwrap_or_else(|| {
            let foreign_key = self.parent_key(field).unwrap_or_default();
            attr::each_column(&foreign_key).all(|column| model.column(column).is_some_and(|key| !is_option(&key.ty)))
        })
    }

    fn scope(&self) -> TokenStream {
        let target = &self.target;
        match &self.scope {
            Some(scope) => quote!({
                let scope: fn(::noolara::record::Query<#target>) -> ::noolara::record::Query<#target> = #scope;
                ::core::option::Option::Some(scope)
            }),
            None => quote!(::core::option::Option::None),
        }
    }

    fn dependent(&self) -> TokenStream {
        attr::option(&self.dependent.map(|dependent| {
            let dependent = format_ident!("{dependent}");
            quote!(::noolara::record::associations::Dependent::#dependent)
        }))
    }
}

pub fn is_option(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|last| last.ident == "Option"))
}

/// The methods of `ModelSchema` that deal with associations, and the model's own ones.
pub struct Expansion {
    pub schema: TokenStream,
    pub methods: TokenStream,
    /// Arms of `assign_attribute`.
    pub assign: TokenStream,
    /// Statements of `normalize`: foreign keys follow parents that were assigned.
    pub normalize: TokenStream,
}

pub fn expand(model: &Model) -> Expansion {
    let a = quote!(::noolara::record::associations);
    let mut expansion =
        Expansion { schema: TokenStream::new(), methods: TokenStream::new(), assign: TokenStream::new(), normalize: TokenStream::new() };
    if model.associations().next().is_none() {
        return expansion;
    }
    let (mut definitions, mut links, mut preloads, mut inverses) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut validate, mut parents, mut children, mut touches) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut dependents, mut dependent_parents) = (Vec::new(), Vec::new());
    let (mut idents, mut names) = (Vec::new(), Vec::new());
    for (field, association) in model.associations() {
        let (ident, name, target, scope) = (&field.ident, &field.name, &association.target, association.scope());
        idents.push(ident);
        names.push(name);
        definitions.push(association.definition(model, field));
        let slot = quote!(|owner| &mut owner.#ident);
        let assign = match association.kind {
            Kind::HasMany => quote!(#a::HasMany::from_loaded(records)),
            _ => quote!(#a::HasOne::from_loaded(records.into_iter().next())),
        };
        let preload = match association.kind {
            Kind::BelongsTo => quote!(preload_parents::<Self, #target>(db, records, #name, nested, #slot)),
            _ => quote!(preload::<Self, #target>(db, records, #name, nested, #scope, |owner, records| owner.#ident = #assign)),
        };
        preloads.push(quote!(#name => #a::#preload,));
        match association.kind {
            Kind::BelongsTo => {
                let foreign_key = association.parent_key(field).unwrap_or_default();
                let is_required = association.is_required(model, field);
                validate.push(quote! {
                    if skip_parent != ::core::option::Option::Some(#foreign_key) {
                        #a::validate_parent::<Self, #target>(self, db, errors, #name, #is_required, #slot).await?;
                    }
                });
                if association.counter_cache.is_some() || association.touch.is_some() {
                    let type_column = attr::option(&association.parent_type(field));
                    let (counter, touch) = (attr::option(&association.counter_cache), attr::option(&association.touch));
                    links.push(quote!(#a::ParentLink::new::<#target>(#foreign_key, #type_column, #counter, #touch)));
                }
                inverses.push(quote! {
                    if foreign_key == #foreign_key {
                        if let ::core::option::Option::Some(parent) = #a::copy_of::<#target>(parent) {
                            self.#ident = #a::BelongsTo::from_loaded(::core::option::Option::Some(parent));
                        }
                    }
                });
                parents.push(quote!(#a::save_parent::<Self, #target>(self, db, #name, #slot).await?;));
                if let Some(dependent) = association.dependent {
                    let dependent = format_ident!("{dependent}");
                    dependent_parents.push(quote! {
                        #a::destroy_parent::<Self, #target>(self, db, #name, #a::Dependent::#dependent, &self.#ident).await?;
                    });
                }
                expansion.normalize.extend(quote!(#a::follow_parent::<Self, #target>(self, #name, #slot);));
            }
            Kind::HasOne => {
                let dependent = association.dependent();
                validate.push(quote!(#a::validate_child::<Self, #target>(db, errors, #name, &mut self.#ident).await?;));
                children.push(quote!(#a::save_child::<Self, #target>(self, db, #name, #scope, #dependent, #slot).await?;));
                if let Some(column) = &association.touch {
                    touches.push(quote!(#a::touch_child::<Self, #target>(self, db, #name, #scope, #column, trail).await?;));
                }
            }
            Kind::HasMany => {
                validate.push(quote!(#a::validate_children::<Self, #target>(db, errors, #name, &mut self.#ident).await?;));
                children.push(quote!(#a::save_children::<Self, #target>(self, db, #name, #scope, #slot).await?;));
            }
        }
        // The rows of a join table without a model make no sense without the record.
        let dependent = match association.join_table {
            Some(_) => attr::option(&Some(quote!(#a::Dependent::DeleteAll))),
            None => association.dependent(),
        };
        if association.kind != Kind::BelongsTo && (association.dependent.is_some() || association.join_table.is_some()) {
            dependents.push(quote! {
                if let ::core::option::Option::Some(dependent) = #dependent {
                    #a::destroy_related::<Self, #target>(self, db, #name, dependent).await?;
                }
            });
        }
        expansion.assign.extend(association.assign_arms(field));
        expansion.methods.extend(association.method(model, field));
    }
    let boxed =
        quote!(::core::pin::Pin<::std::boxed::Box<dyn ::core::future::Future<Output = ::noolara::Result<()>> + ::core::marker::Send + 'a>>);
    let done = quote!(::core::result::Result::Ok(()));
    let parent_links = (!links.is_empty()).then(|| {
        quote! {
            fn parent_links() -> &'static [#a::ParentLink] {
                const LINKS: &[#a::ParentLink] = &[#(#links),*];
                LINKS
            }
        }
    });
    let remember_parent = (!inverses.is_empty()).then(|| {
        quote! {
            #[allow(clippy::collapsible_if)]
            fn remember_parent(&mut self, foreign_key: &str, parent: &dyn ::core::any::Any) {
                #(#inverses)*
            }
        }
    });
    let step = |name: &str, receiver: TokenStream, more: Option<TokenStream>, steps: Vec<TokenStream>| {
        let name = format_ident!("{name}");
        (!steps.is_empty()).then(|| {
            quote! {
                fn #name<'a>(#receiver, db: &'a ::noolara::record::Db, #more) -> #boxed {
                    ::std::boxed::Box::pin(async move {
                        #(#steps)*
                        #done
                    })
                }
            }
        })
    };
    let steps = [
        step("save_parents", quote!(&'a mut self), None, parents),
        step("save_children", quote!(&'a mut self), None, children),
        step("touch_children", quote!(&'a self), Some(quote!(trail: &'a #a::Trail<'a>)), touches),
        step("destroy_dependents", quote!(&'a self), None, dependents),
        step("destroy_parents", quote!(&'a self), None, dependent_parents),
    ];
    expansion.schema = quote! {
        fn associations() -> &'static [#a::Association] {
            static ASSOCIATIONS: ::std::sync::OnceLock<::std::vec::Vec<#a::Association>> = ::std::sync::OnceLock::new();
            ASSOCIATIONS.get_or_init(|| ::std::vec![#(#definitions),*])
        }

        #parent_links

        fn preload_association<'a>(
            db: &'a ::noolara::record::Db,
            records: &'a mut [Self],
            name: &str,
            nested: &'a [::std::string::String],
        ) -> #boxed {
            match name {
                #(#preloads)*
                _ => {
                    let error = #a::unknown_association::<Self>(name);
                    ::std::boxed::Box::pin(async move { ::core::result::Result::Err(error) })
                }
            }
        }

        fn is_association_loaded(&self, name: &str) -> bool {
            match name {
                #(#names => self.#idents.is_loaded(),)*
                _ => false,
            }
        }

        fn has_unsaved_associations(&self) -> bool {
            false #(|| self.#idents.has_changes())*
        }

        fn reset_associations(&mut self) {
            #(self.#idents.reset();)*
        }

        #remember_parent

        #[allow(unused_variables)]
        fn validate_associations<'a>(
            &'a mut self,
            db: &'a ::noolara::record::Db,
            errors: &'a mut ::noolara::record::Errors,
            skip_parent: ::core::option::Option<&'a str>,
        ) -> #boxed {
            ::std::boxed::Box::pin(async move {
                #(#validate)*
                #done
            })
        }

        #(#steps)*
    };
    expansion
}

impl Association {
    /// The entry in `associations()`.
    fn definition(&self, model: &Model, field: &Field) -> TokenStream {
        let a = quote!(::noolara::record::associations);
        let (name, target, owner) = (&field.name, &self.target, &model.name);
        let kind = match self.kind {
            Kind::BelongsTo => quote!(BelongsTo),
            Kind::HasOne => quote!(HasOne),
            Kind::HasMany => quote!(HasMany),
        };
        let conventional = || self.parent_key(field).or_else(|| self.counterpart.as_ref().map(|name| format!("{name}_id")));
        let foreign_key = match self.foreign_key.clone().or_else(conventional) {
            Some(foreign_key) => quote!(::std::string::String::from(#foreign_key)),
            None => quote!(::noolara::support::inflector::foreign_key(#owner)),
        };
        let type_column = attr::option(&self.type_column(field).map(|column| quote!(::std::string::String::from(#column))));
        let targets = match self.is_polymorphic {
            true => quote!(#a::targets_of::<#target>()),
            false => quote!(::std::vec![#a::Target::of::<#target>()]),
        };
        let stored_name = model.stored_name();
        let through = match (&self.through, &self.join_table) {
            (Some(via), _) => {
                let source = attr::option(&self.source);
                quote!(::core::option::Option::Some(#a::Through::Association { name: #via, source: #source }))
            }
            (None, Some(join)) => {
                let table = match &join.name {
                    Some(table) => quote!(::std::string::String::from(#table)),
                    None => quote!(#a::join_table_name::<Self, #target>()),
                };
                let target_key = match &join.target_key {
                    Some(key) => quote!(::std::string::String::from(#key)),
                    None => quote!(::noolara::support::inflector::foreign_key(<#target as ::noolara::record::ModelSchema>::model_name())),
                };
                quote!(::core::option::Option::Some(#a::Through::Table { table: #table, target_key: #target_key }))
            }
            (None, None) => quote!(::core::option::Option::None),
        };
        quote! {
            #a::Association {
                name: #name,
                kind: #a::AssociationKind::#kind,
                owner: #stored_name,
                targets: #targets,
                foreign_key: #foreign_key,
                type_column: #type_column,
                through: #through,
            }
        }
    }

    /// `post.comments()` or `comment.post(db)`.
    fn method(&self, model: &Model, field: &Field) -> TokenStream {
        let a = quote!(::noolara::record::associations);
        let (vis, ident, name, target, scope) = (&field.vis, &field.ident, &field.name, &self.target, self.scope());
        let model_name = target_name(target);
        match self.kind {
            Kind::HasMany => {
                let doc = format!("The `{model_name}` records of this one, as a query. Load the field `{name}` to have them at hand.");
                quote! {
                    #[doc = #doc]
                    #vis fn #ident(&self) -> ::noolara::record::Query<#target> {
                        #a::related::<Self, #target>(self, #name, #scope)
                    }
                }
            }
            Kind::HasOne => {
                let doc = format!("The `{model_name}` of this record, if there is one.");
                quote! {
                    #[doc = #doc]
                    #vis async fn #ident(&self, db: &::noolara::record::Db) -> ::noolara::Result<::core::option::Option<#target>> {
                        #a::load_one::<Self, #target>(self, db, #name, &self.#ident, #scope).await
                    }
                }
            }
            Kind::BelongsTo if self.is_required(model, field) => {
                let doc = format!("The `{model_name}` this record belongs to.");
                quote! {
                    #[doc = #doc]
                    #vis async fn #ident(&self, db: &::noolara::record::Db) -> ::noolara::Result<#target> {
                        #a::load_required_parent::<Self, #target>(self, db, #name, &self.#ident).await
                    }
                }
            }
            Kind::BelongsTo => {
                let doc = format!("The `{model_name}` this record belongs to, if there is one.");
                quote! {
                    #[doc = #doc]
                    #vis async fn #ident(&self, db: &::noolara::record::Db) -> ::noolara::Result<::core::option::Option<#target>> {
                        #a::load_parent::<Self, #target>(self, db, #name, &self.#ident).await
                    }
                }
            }
        }
    }

    /// `comments_attributes` and `tag_ids`.
    fn assign_arms(&self, field: &Field) -> TokenStream {
        let a = quote!(::noolara::record::associations);
        let (ident, name, target) = (&field.ident, &field.name, &self.target);
        let mut arms = TokenStream::new();
        if let Some(Nested { allow_destroy, reject_blank }) = &self.nested {
            let param = format!("{name}_attributes");
            let options = quote!(#a::Nested { allow_destroy: #allow_destroy, reject_blank: #reject_blank });
            let assign = match self.kind {
                Kind::BelongsTo => {
                    quote!(assign_nested_parent::<Self, #target>(self, #name, param, #options, |owner| &mut owner.#ident))
                }
                Kind::HasOne => quote!(assign_nested_one(&mut self.#ident, param, #options)),
                Kind::HasMany => quote!(assign_nested_many(&mut self.#ident, param, #options)),
            };
            arms.extend(quote!(#param => #a::#assign?,));
        }
        if self.is_many() {
            arms.extend(quote!(name if #a::is_ids_param(name, #name) => #a::assign_ids(&mut self.#ident, param)?,));
        }
        arms
    }
}

/// The last part of a type's path, for documentation.
fn target_name(ty: &Type) -> String {
    match ty {
        Type::Path(path) => path.path.segments.last().map(|last| last.ident.to_string()).unwrap_or_default(),
        _ => format!("{:?}", Span::call_site()),
    }
}
