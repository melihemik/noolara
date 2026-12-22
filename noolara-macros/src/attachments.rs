//! Fields of type `HasOneAttached` and `HasManyAttached`.

use crate::attributes as attr;
use crate::model::{Field, Kind, Model};
use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Expr, ExprArray, ExprLit, Lit, Result, Type};

pub struct Attachment {
    is_many: bool,
    service: Option<String>,
    dependent: Dependent,
    variants: Vec<Variant>,
}

/// `variant(name = "thumb", resize_to_fill = [100, 100], preprocessed)`
struct Variant {
    name: String,
    /// Calls that describe it.
    steps: TokenStream,
    is_preprocessed: bool,
}

impl Variant {
    fn parse(meta: &ParseNestedMeta) -> Result<Variant> {
        let mut variant = Variant { name: String::new(), steps: TokenStream::new(), is_preprocessed: false };
        let mut is_resized = false;
        meta.parse_nested_meta(|meta| {
            let name = attr::name(&meta);
            let step = match name.as_str() {
                "name" => {
                    variant.name = attr::string(&meta)?;
                    return Ok(());
                }
                "preprocessed" => {
                    variant.is_preprocessed = true;
                    return Ok(());
                }
                "crop" => {
                    let [x, y, width, height] = numbers(&meta, "[x, y, width, height]")?;
                    quote!(.crop(#x, #y, #width, #height))
                }
                "rotate" => {
                    let degrees = attr::integer(&meta)? as u32;
                    if !degrees.is_multiple_of(90) {
                        return Err(meta.error("images can only be turned by 90, 180 or 270 degrees"));
                    }
                    quote!(.rotate(#degrees))
                }
                "resize_to_limit" | "resize_to_fit" | "resize_to_fill" | "resize_and_pad" => {
                    if std::mem::replace(&mut is_resized, true) {
                        return Err(meta.error("a variant can only be resized once"));
                    }
                    let (method, [width, height]) = (format_ident!("{name}"), numbers(&meta, "[width, height]")?);
                    quote!(.#method(#width, #height))
                }
                "background" => {
                    let colour = attr::string(&meta)?;
                    let [red, green, blue] = parse_colour(&colour).ok_or_else(|| meta.error("expected a colour like \"#ffcc00\""))?;
                    quote!(.background([#red, #green, #blue]))
                }
                "grayscale" => quote!(.grayscale()),
                "format" => {
                    let format = match attr::string(&meta)?.as_str() {
                        "jpeg" | "jpg" => quote!(Jpeg),
                        "png" => quote!(Png),
                        "webp" => quote!(Webp),
                        _ => return Err(meta.error("expected \"jpeg\", \"png\" or \"webp\"")),
                    };
                    quote!(.format(::noolara::storage::ImageFormat::#format))
                }
                "quality" => match attr::integer(&meta)? {
                    quality @ 1..=100 => {
                        let quality = quality as u8;
                        quote!(.quality(#quality))
                    }
                    _ => return Err(meta.error("the quality is a number from 1 to 100")),
                },
                _ => {
                    let sizes = "resize_to_limit, resize_to_fit, resize_to_fill, resize_and_pad";
                    let expected = format!("name, crop, rotate, {sizes}, background, grayscale, format, quality or preprocessed");
                    return Err(attr::unknown(&meta, &expected));
                }
            };
            variant.steps.extend(step);
            Ok(())
        })?;
        if variant.name.is_empty() {
            return Err(meta.error("the variant needs a name: variant(name = \"thumb\", ...)"));
        }
        Ok(variant)
    }

    fn definition(&self) -> TokenStream {
        let Variant { name, steps, is_preprocessed } = self;
        quote! {
            ::noolara::storage::NamedVariant {
                name: #name, variation: ::noolara::storage::Variation::new() #steps, is_preprocessed: #is_preprocessed,
            }
        }
    }
}

/// `name = [100, 200]`. `_` is for a side that doesn't matter.
fn numbers<const N: usize>(meta: &ParseNestedMeta, expected: &str) -> Result<[u32; N]> {
    let list: ExprArray = meta.value()?.parse()?;
    let numbers = list.elems.iter().map(|item| match item {
        Expr::Lit(ExprLit { lit: Lit::Int(number), .. }) => number.base10_parse(),
        Expr::Infer(_) => Ok(u32::MAX),
        other => attr::error(other.span(), "expected a number, or `_` for a side that doesn't matter"),
    });
    let numbers = numbers.collect::<Result<Vec<u32>>>()?;
    numbers.try_into().or_else(|_| attr::error(list.span(), format!("expected {expected}")))
}

/// `#ffcc00`
fn parse_colour(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#').filter(|digits| digits.len() == 6)?;
    let [_, red, green, blue] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
    Some([red, green, blue])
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
        let mut attachment = Attachment { is_many, service: None, dependent: Dependent::PurgeLater, variants: Vec::new() };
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
                "variant" => {
                    let variant = Variant::parse(&meta)?;
                    if attachment.variants.iter().any(|other| other.name == variant.name) {
                        return Err(meta.error(format!("there are two variants called {:?}", variant.name)));
                    }
                    attachment.variants.push(variant);
                }
                _ => return Err(attr::unknown(&meta, "service, dependent or variant")),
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
        let variants = self.variants.iter().map(Variant::definition);
        quote! {
            ::noolara::storage::AttachmentOptions {
                name: #name, is_many: #is_many, service: #service, dependent: ::noolara::storage::Dependent::#dependent, is_counted: #is_counted,
                variants: &[#(#variants),*],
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
