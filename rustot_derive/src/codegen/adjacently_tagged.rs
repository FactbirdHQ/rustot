//! Code generation for adjacently-tagged enum types
//!
//! Adjacently-tagged enums use `#[serde(tag = "...", content = "...")]` to serialize
//! as a struct with separate fields for the discriminant and content. This is used
//! when variant data needs to be independently updatable from the variant selection.
//!
//! # Example
//!
//! ```ignore
//! #[shadow_node]
//! #[serde(tag = "mode", content = "config", rename_all = "lowercase")]
//! pub enum PortMode {
//!     #[default]
//!     Inactive,
//!     Sio(SioConfig),
//! }
//! ```
//!
//! # Why Adjacently-Tagged Needs Special Handling
//!
//! With adjacently-tagged enums, a delta can update:
//! 1. Just the variant (mode), without changing config
//! 2. Just the config, without changing variant
//! 3. Both mode and config together
//!
//! This requires a **struct delta** with optional `mode` and `config` fields, rather than
//! the enum delta used for externally-tagged enums.
//!
//! # Generated Types
//!
//! For `PortMode` above, this generates:
//!
//! - **`PortModeVariant`**: A unit enum for the discriminant (`Inactive`, `Sio`)
//!   - Used as `Delta.mode: Option<PortModeVariant>`
//!   - Serializes to the tag field value (e.g., `"inactive"`, `"sio"`)
//!
//! - **`DeltaPortModeConfig`**: Config delta enum (only variants with data)
//!   - `DeltaPortModeConfig::Sio(DeltaSioConfig)`
//!   - Used as `Delta.config: Option<DeltaPortModeConfig>`
//!   - Unit variants like `Inactive` have no config to delta
//!
//! - **`DeltaPortMode`**: Struct with optional fields
//!   - `mode: Option<PortModeVariant>` - changes which variant is active
//!   - `config: Option<DeltaPortModeConfig>` - updates inner data of active variant
//!
//! - **`ReportedPortMode`**: Matches the original enum structure
//!   - Custom `Serialize` impl to output adjacently-tagged format
//!
//! # KV Storage
//!
//! Uses the same `/_variant` key pattern as simple enums. When the variant has data,
//! inner fields are stored under `/{variant_name}/...` prefixes.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, Ident};

use crate::attr::{
    get_serde_rename_all, get_serde_tag_content, get_variant_serde_name, has_default_attr,
    has_default_unknown_variant,
};

#[cfg(feature = "kv_persist")]
use super::helpers::build_max_key_len_expr;
#[cfg(feature = "kv_persist")]
use super::kv_codegen::{self, VARIANT_KEY_PATH};
use super::CodegenOutput;

/// Generate code for an adjacently-tagged enum type
pub(crate) fn generate_adjacently_tagged_enum_code(
    input: &DeriveInput,
    delta_name: &Ident,
    reported_name: &Ident,
    krate: &TokenStream,
) -> syn::Result<CodegenOutput> {
    let name = &input.ident;
    let vis = &input.vis;

    let variants = match &input.data {
        Data::Enum(data) => &data.variants,
        _ => return Err(syn::Error::new_spanned(input, "expected enum")),
    };

    // Get serde attributes
    let (tag_key, content_key) = get_serde_tag_content(&input.attrs);
    let tag_key = tag_key.ok_or_else(|| {
        syn::Error::new_spanned(
            input,
            "adjacently-tagged enum requires #[serde(tag = \"...\")]",
        )
    })?;
    let content_key = content_key.ok_or_else(|| {
        syn::Error::new_spanned(
            input,
            "adjacently-tagged enum requires #[serde(content = \"...\")]",
        )
    })?;
    let rename_all = get_serde_rename_all(&input.attrs);

    // Find default variant
    let default_variant = variants.iter().find(|v| has_default_attr(&v.attrs));

    // Type names for generated types
    let variant_enum_name = format_ident!("{}Variant", name);

    let unknown_tag_arm = if has_default_unknown_variant(&input.attrs) {
        quote! {
            Err(_) => {
                // Unknown variant — resolve from KV state
                let resolved = resolver.resolve(path).await
                    .and_then(|s| s.parse::<#variant_enum_name>().ok());
                (resolved, resolved.is_some())
            }
        }
    } else {
        quote! { Err(_) => return Err(#krate::shadows::ParseError::UnknownVariant), }
    };
    let delta_config_name = format_ident!("{}Config", delta_name);
    let desired_name = format_ident!("Desired{}", name);

    // Collect variant info
    let mut variant_enum_variants = Vec::new(); // For PortModeVariant
    let mut delta_config_variants = Vec::new(); // For DeltaPortModeConfig (only variants with data)
    let mut reported_variants = Vec::new(); // For ReportedPortMode
    let mut variant_names = Vec::new(); // Serde names for all variants
    let mut variant_idents = Vec::new(); // Rust idents for all variants
    let mut reported_from_impls: Vec<TokenStream> = Vec::new();
    let mut delta_from_impls: Vec<TokenStream> = Vec::new();

    // For apply_delta - mode switching
    let mut mode_switch_arms = Vec::new();

    // For apply_delta - config application
    let mut config_apply_arms = Vec::new();

    // For into_reported - full conversion
    let mut into_reported_arms = Vec::new();

    // For into_delta - full delta conversion
    let mut into_delta_arms: Vec<TokenStream> = Vec::new();

    // For into_partial_reported - match on self and construct Reported directly
    let mut into_partial_reported_arms = Vec::new();

    // For schema hash
    let mut schema_hash_code = Vec::new();

    // For custom Serialize - flat union. Only non-opaque newtype siblings
    // appear here; opaque inner types have no field-level Reported shape to
    // null-pad with.
    let mut inactive_variant_field_nulls = Vec::new(); // field names to null when not active

    // Track which variants have data (for DeltaConfig enum). The bool is
    // `is_opaque`, parsed from `#[shadow_attr(opaque)]` on the variant field.
    let mut variants_with_data: Vec<(&syn::Variant, String, bool)> = Vec::new();

    // For DesiredFoo enum
    let mut desired_variants = Vec::new();
    let mut from_desired_arms = Vec::new();

    // For async parse_delta config arms (uses parse_delta instead of serde)
    let mut parse_delta_config_arms: Vec<TokenStream> = Vec::new();
    let mut reported_diff_arms: Vec<TokenStream> = Vec::new();

    for variant in variants {
        let variant_ident = &variant.ident;
        let serde_name = get_variant_serde_name(variant, rename_all.as_deref());

        variant_names.push(serde_name.clone());
        variant_idents.push(variant_ident.clone());

        // Add to variant discriminant enum
        variant_enum_variants.push(quote! { #variant_ident, });

        match &variant.fields {
            Fields::Unit => {
                // Unit variant - no data
                reported_variants.push(quote! { #variant_ident, });
                desired_variants.push(quote! { #variant_ident, });
                from_desired_arms.push(quote! {
                    #desired_name::#variant_ident => #delta_name {
                        mode: #krate::shadows::DeltaMode::Known(#variant_enum_name::#variant_ident),
                        config: #krate::shadows::DeltaContent::Absent,
                    },
                });

                // Only switch to this variant if not already in it
                mode_switch_arms.push(quote! {
                    #variant_enum_name::#variant_ident => {
                        if !matches!(self, Self::#variant_ident) {
                            *self = Self::#variant_ident;
                        }
                    }
                });

                // into_reported: unit variant
                into_reported_arms.push(quote! {
                    Self::#variant_ident => Self::Reported::#variant_ident,
                });

                // into_delta: unit variant — mode only, no config
                into_delta_arms.push(quote! {
                    Self::#variant_ident => #delta_name {
                        mode: #krate::shadows::DeltaMode::Known(#variant_enum_name::#variant_ident),
                        config: #krate::shadows::DeltaContent::Absent,
                    },
                });

                // into_partial_reported: unit variant has no inner state
                into_partial_reported_arms.push(quote! {
                    Self::#variant_ident => Self::Reported::#variant_ident,
                });

                // reported_diff: unit variants with same discriminant → no change
                reported_diff_arms.push(quote! {
                    (#reported_name::#variant_ident, #reported_name::#variant_ident) => false,
                });

                // Schema hash for unit variant
                let variant_bytes = serde_name.as_bytes();
                schema_hash_code.push(quote! {
                    h = #krate::shadows::fnv1a_bytes(h, &[#(#variant_bytes),*]);
                });
            }
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                // Newtype variant - has data. Opaqueness is opted in via
                // `#[shadow_attr(opaque)]` on the variant field. It controls
                // both:
                //   - Wire shape: opaque variants serialize as a scalar under
                //     the content key; non-opaque variants serialize as a
                //     nested map keyed by the inner type's Reported fields,
                //     with sibling fields nulled.
                //   - From impls: opaque variants take `#inner_ty` directly to
                //     avoid the E0119 collision with `impl<T> From<T> for T`
                //     when the ShadowNode projection collapses to Self (see
                //     below).
                let variant_field_attrs =
                    crate::attr::FieldAttrs::from_attrs(&fields.unnamed[0].attrs);
                let is_opaque = variant_field_attrs.is_opaque();
                let inner_ty = &fields.unnamed[0].ty;

                variants_with_data.push((variant, serde_name.clone(), is_opaque));

                // Nested ShadowNode
                let delta_inner_ty = quote! { <#inner_ty as #krate::shadows::ShadowNode>::Delta };
                let reported_inner_ty =
                    quote! { <#inner_ty as #krate::shadows::ShadowNode>::Reported };

                delta_config_variants.push(quote! { #variant_ident(#delta_inner_ty), });
                reported_variants.push(quote! { #variant_ident(#reported_inner_ty), });
                desired_variants.push(quote! { #variant_ident(#delta_inner_ty), });

                // For opaque variants the projection `<#inner_ty as
                // ShadowNode>::Reported` collapses to `#inner_ty`, producing
                // `impl From<X> for X` which collides with core's `impl<T>
                // From<T> for T` (E0119). Coherence works inside this crate
                // because rustc normalizes the projection through local trait
                // impls, but breaks for external consumers — so opaque
                // variants take `#inner_ty` directly.
                if is_opaque {
                    reported_from_impls.push(quote! {
                        impl From<#inner_ty> for #reported_name {
                            fn from(inner: #inner_ty) -> Self {
                                Self::#variant_ident(inner)
                            }
                        }
                    });
                    delta_from_impls.push(quote! {
                        impl From<#inner_ty> for #delta_config_name {
                            fn from(inner: #inner_ty) -> Self {
                                Self::#variant_ident(inner)
                            }
                        }
                    });
                } else {
                    reported_from_impls.push(quote! {
                        impl From<#reported_inner_ty> for #reported_name {
                            fn from(inner: #reported_inner_ty) -> Self {
                                Self::#variant_ident(inner)
                            }
                        }
                    });
                    delta_from_impls.push(quote! {
                        impl From<#delta_inner_ty> for #delta_config_name {
                            fn from(inner: #delta_inner_ty) -> Self {
                                Self::#variant_ident(inner)
                            }
                        }
                    });
                }
                from_desired_arms.push(quote! {
                    #desired_name::#variant_ident(config) => #delta_name {
                        mode: #krate::shadows::DeltaMode::Known(#variant_enum_name::#variant_ident),
                        config: #krate::shadows::DeltaContent::Value(#delta_config_name::#variant_ident(config)),
                    },
                });

                // Only switch to this variant if not already in it
                mode_switch_arms.push(quote! {
                    #variant_enum_name::#variant_ident => {
                        if !matches!(self, Self::#variant_ident(_)) {
                            *self = Self::#variant_ident(Default::default());
                        }
                    }
                });

                config_apply_arms.push(quote! {
                    (Self::#variant_ident(ref mut inner), #delta_config_name::#variant_ident(ref delta_inner)) => {
                        inner.apply_delta(delta_inner);
                    }
                });

                // into_reported: delegate to inner's into_reported
                into_reported_arms.push(quote! {
                    Self::#variant_ident(ref inner) => {
                        Self::Reported::#variant_ident(#krate::shadows::ShadowNode::into_reported(inner))
                    }
                });

                // into_delta: delegate to inner's into_delta
                into_delta_arms.push(quote! {
                    Self::#variant_ident(ref inner) => #delta_name {
                        mode: #krate::shadows::DeltaMode::Known(#variant_enum_name::#variant_ident),
                        config: #krate::shadows::DeltaContent::Value(
                            #delta_config_name::#variant_ident(#krate::shadows::ShadowNode::into_delta(inner))
                        ),
                    },
                });

                // into_partial_reported: get inner delta from config if matching, else use default
                into_partial_reported_arms.push(quote! {
                    Self::#variant_ident(ref inner) => {
                        let inner_delta = match &delta.config {
                            #krate::shadows::DeltaContent::Value(#delta_config_name::#variant_ident(d)) => d.clone(),
                            _ => Default::default(),
                        };
                        Self::Reported::#variant_ident(inner.into_partial_reported(&inner_delta))
                    }
                });

                // reported_diff: same newtype variant → recurse into inner
                reported_diff_arms.push(quote! {
                    (#reported_name::#variant_ident(ref mut new_inner), #reported_name::#variant_ident(ref old_inner)) => {
                        #krate::shadows::ReportedDiff::diff(new_inner, old_inner)
                    },
                });

                // For flat union serialize - use ReportedFields. Opaque inner
                // types serialize as scalars and have no field names to null
                // when sibling variants are active, so they don't appear here.
                if !is_opaque {
                    inactive_variant_field_nulls.push((variant_ident.clone(), inner_ty.clone()));
                }

                // Schema hash for newtype variant
                let variant_bytes = serde_name.as_bytes();
                schema_hash_code.push(quote! {
                    h = #krate::shadows::fnv1a_bytes(h, &[#(#variant_bytes),*]);
                    h = #krate::shadows::fnv1a_u64(h, <#inner_ty as #krate::shadows::ShadowNode>::SCHEMA_HASH);
                });

                // parse_delta config arm - call parse_delta on inner type (async)
                parse_delta_config_arms.push(quote! {
                    (Some(#variant_enum_name::#variant_ident), Some(config_bytes)) => {
                        // Build nested path for the inner type
                        let mut nested_path: #krate::__macro_support::heapless::String<64> = #krate::__macro_support::heapless::String::new();
                        let _ = nested_path.push_str(path);
                        if !path.is_empty() {
                            let _ = nested_path.push('/');
                        }
                        let _ = nested_path.push_str(#serde_name);
                        let inner_delta = <#inner_ty as #krate::shadows::ShadowNode>::parse_delta(
                            config_bytes,
                            &nested_path,
                            resolver
                        ).await?;
                        Some(#delta_config_name::#variant_ident(inner_delta))
                    }
                });
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    variant,
                    "only unit and newtype enum variants are supported",
                ));
            }
        }
    }

    // Build SCHEMA_HASH const
    let schema_hash_const = quote! {
        {
            let mut h = #krate::shadows::FNV1A_INIT;
            #(#schema_hash_code)*
            h
        }
    };

    // Generate the serde rename_all attribute if present
    let rename_all_attr = rename_all.as_ref().map(|ra| {
        quote! { #[serde(rename_all = #ra)] }
    });

    // =========================================================================
    // 1. Generate Variant Discriminant Enum
    // =========================================================================
    let variant_default_impl = if let Some(default_var) = default_variant {
        let default_var_ident = &default_var.ident;
        quote! {
            impl Default for #variant_enum_name {
                fn default() -> Self {
                    Self::#default_var_ident
                }
            }
        }
    } else {
        TokenStream::new()
    };

    // Generate FromStr match arms for variant enum
    let from_str_arms: Vec<TokenStream> = variant_idents
        .iter()
        .zip(variant_names.iter())
        .map(|(ident, serde_name)| {
            quote! {
                #serde_name => Ok(Self::#ident),
            }
        })
        .collect();

    let variant_enum_type = quote! {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, ::serde::Serialize)]
        #rename_all_attr
        #vis enum #variant_enum_name {
            #(#variant_enum_variants)*
        }

        #variant_default_impl

        impl ::core::str::FromStr for #variant_enum_name {
            type Err = ();

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    #(#from_str_arms)*
                    _ => Err(()),
                }
            }
        }
    };

    // =========================================================================
    // 2. Generate Delta Config Enum (only variants with data)
    // =========================================================================
    let delta_config_type = if delta_config_variants.is_empty() {
        // No variants with data - don't generate the config enum
        TokenStream::new()
    } else {
        // No Deserialize - inner delta types don't have it, we use parse_delta instead.
        // Untagged: the active variant is indicated by the outer `mode` field in the
        // adjacently-tagged layout, so the content must serialize as just the inner
        // value (not wrapped under the variant name).
        quote! {
            #[derive(Clone, ::serde::Serialize)]
            #[serde(untagged)]
            #vis enum #delta_config_name {
                #(#delta_config_variants)*
            }
        }
    };

    // =========================================================================
    // 3. Generate Struct-Shaped Delta
    // =========================================================================
    let config_field_for_struct = if delta_config_variants.is_empty() {
        TokenStream::new()
    } else {
        let delta_content_absent_fn = format!("{}::shadows::delta_content_is_absent", krate);
        quote! {
            #[serde(rename = #content_key, skip_serializing_if = #delta_content_absent_fn)]
            pub config: #krate::shadows::DeltaContent<#delta_config_name>,
        }
    };

    // NOTE: from_json method removed - parsing is now done directly in parse_delta
    // which allows async calls to nested parse_delta methods

    // Generate Desired enum — user-facing type for update_desired()
    let desired_default_impl = if let Some(default_var) = default_variant {
        let default_var_ident = &default_var.ident;
        quote! {
            impl Default for #desired_name {
                fn default() -> Self {
                    Self::#default_var_ident
                }
            }
        }
    } else {
        TokenStream::new()
    };

    let desired_type = quote! {
        #vis enum #desired_name {
            #(#desired_variants)*
        }

        #desired_default_impl

        impl From<#desired_name> for #delta_name {
            fn from(d: #desired_name) -> Self {
                match d {
                    #(#from_desired_arms)*
                }
            }
        }
    };

    // Generate Delta type (no Deserialize - uses parse_delta instead)
    let delta_mode_absent_fn = format!("{}::shadows::delta_mode_is_absent", krate);
    let delta_type = quote! {
        #variant_enum_type

        #delta_config_type

        #[derive(Clone, Default, ::serde::Serialize)]
        #vis struct #delta_name {
            #[serde(rename = #tag_key, skip_serializing_if = #delta_mode_absent_fn)]
            pub mode: #krate::shadows::DeltaMode<#variant_enum_name>,
            #config_field_for_struct
        }

        #desired_type
    };

    // =========================================================================
    // 4. Generate Reported Enum with Custom Serialize
    // =========================================================================
    let reported_default_impl = if let Some(default_var) = default_variant {
        let default_var_ident = &default_var.ident;
        match &default_var.fields {
            Fields::Unit => quote! {
                impl Default for #reported_name {
                    fn default() -> Self {
                        Self::#default_var_ident
                    }
                }
            },
            Fields::Unnamed(_) => quote! {
                impl Default for #reported_name {
                    fn default() -> Self {
                        Self::#default_var_ident(Default::default())
                    }
                }
            },
            _ => TokenStream::new(),
        }
    } else {
        TokenStream::new()
    };

    // Sibling data variants whose Reported fields should be nulled when this
    // variant is active. `inactive_variant_field_nulls` already excludes
    // opaque siblings, so a non-empty list here means at least one non-opaque
    // sibling exists — used both for unit variants (whether to emit a content
    // map at all) and newtype variants (which fields to null-pad).
    let has_non_opaque_sibling = !inactive_variant_field_nulls.is_empty();

    // Build serialize match arms - content is nested under content_key with nulls for inactive variants
    let combined_serialize_arms: Vec<TokenStream> = variant_idents
        .iter()
        .enumerate()
        .map(|(i, variant_ident)| {
            let serde_name = &variant_names[i];

            let sibling_inner_tys: Vec<&syn::Type> = inactive_variant_field_nulls
                .iter()
                .filter(|(other_ident, _)| other_ident != variant_ident)
                .map(|(_, ty)| ty)
                .collect();

            let variant_data = variants_with_data
                .iter()
                .find(|(v, _, _)| v.ident == *variant_ident);

            // A sibling field sharing a name with one of the active variant's
            // fields is the active variant's, so it is not nulled.
            let active_fields = variant_data
                .and_then(|(v, _, _)| match &v.fields {
                    Fields::Unnamed(f) if f.unnamed.len() == 1 => Some(&f.unnamed[0].ty),
                    _ => None,
                })
                .map(|ty| quote! {
                    <<#ty as #krate::shadows::ShadowNode>::Reported as #krate::shadows::ReportedFields>::FIELD_NAMES
                })
                .unwrap_or_else(|| quote! { &[] });

            let nulls: Vec<TokenStream> = sibling_inner_tys
                .iter()
                .map(|inner_ty| {
                    quote! {
                        #krate::shadows::serialize_null_fields_except(
                            <<#inner_ty as #krate::shadows::ShadowNode>::Reported as #krate::shadows::ReportedFields>::FIELD_NAMES,
                            #active_fields,
                            &mut content_map
                        )?;
                    }
                })
                .collect();

            if let Some((_, _, is_opaque)) = variant_data {
                if *is_opaque {
                    // Opaque newtype variant: serialize the inner value as a
                    // scalar directly under the content key. No nested map,
                    // no sibling null-padding (opaque inners have no field
                    // shape to null against).
                    quote! {
                        Self::#variant_ident(ref content) => {
                            map.serialize_entry(#tag_key, #serde_name)?;
                            map.serialize_entry(#content_key, content)?;
                        }
                    }
                } else {
                    // Non-opaque newtype variant: serialize as a nested map of
                    // the inner type's Reported fields, with sibling fields
                    // nulled so cloud state clears stale entries on a switch.
                    quote! {
                        Self::#variant_ident(ref content) => {
                            map.serialize_entry(#tag_key, #serde_name)?;
                            struct ContentWrapper<'a, C>(&'a C, core::marker::PhantomData<fn() -> ()>);
                            impl<'a, C: #krate::shadows::ReportedFields + ::serde::Serialize> ::serde::Serialize for ContentWrapper<'a, C> {
                                fn serialize<SS>(&self, serializer: SS) -> Result<SS::Ok, SS::Error>
                                where
                                    SS: ::serde::Serializer,
                                {
                                    use ::serde::ser::SerializeMap;
                                    let mut content_map = serializer.serialize_map(None)?;
                                    self.0.serialize_into_map(&mut content_map)?;
                                    #(#nulls)*
                                    content_map.end()
                                }
                            }
                            map.serialize_entry(#content_key, &ContentWrapper(content, core::marker::PhantomData))?;
                        }
                    }
                }
            } else if has_non_opaque_sibling {
                // Unit variant with at least one non-opaque sibling: emit a
                // null-only content map so cloud state clears the previously
                // active variant's fields.
                quote! {
                    Self::#variant_ident => {
                        map.serialize_entry(#tag_key, #serde_name)?;
                        struct NullContentWrapper;
                        impl ::serde::Serialize for NullContentWrapper {
                            fn serialize<SS>(&self, serializer: SS) -> Result<SS::Ok, SS::Error>
                            where
                                SS: ::serde::Serializer,
                            {
                                use ::serde::ser::SerializeMap;
                                let mut content_map = serializer.serialize_map(None)?;
                                #(#nulls)*
                                content_map.end()
                            }
                        }
                        map.serialize_entry(#content_key, &NullContentWrapper)?;
                    }
                }
            } else {
                // Unit variant with no non-opaque siblings: nothing to null,
                // so emit just the tag.
                quote! {
                    Self::#variant_ident => {
                        map.serialize_entry(#tag_key, #serde_name)?;
                    }
                }
            }
        })
        .collect();

    // Total fields is now just 1 (mode) or 2 (mode + content) since content is nested
    let has_any_data_variants = !variants_with_data.is_empty();
    let total_fields_expr = if has_any_data_variants {
        quote! { 2usize } // mode + content
    } else {
        quote! { 1usize } // just mode
    };

    let reported_type = quote! {
        #[derive(Clone)]
        #vis enum #reported_name {
            #(#reported_variants)*
        }

        #reported_default_impl

        impl ::serde::Serialize for #reported_name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: ::serde::Serializer,
            {
                use ::serde::ser::SerializeMap;
                use #krate::shadows::ReportedFields;

                const TOTAL_FIELDS: usize = #total_fields_expr;
                let mut map = serializer.serialize_map(Some(TOTAL_FIELDS))?;
                match self {
                    #(#combined_serialize_arms)*
                }
                map.end()
            }
        }

        #(#reported_from_impls)*
        #(#delta_from_impls)*
    };

    // =========================================================================
    // 5. Generate ShadowNode Implementation (always available)
    // =========================================================================

    // Config apply handling - if no config variants, no config handling needed
    let config_apply_code = if config_apply_arms.is_empty() {
        TokenStream::new()
    } else {
        quote! {
            if let #krate::shadows::DeltaContent::Value(ref config) = delta.config {
                match (self, config) {
                    #(#config_apply_arms)*
                    _ => { /* Variant mismatch - ignore config if variant doesn't match */ }
                }
            }
        }
    };

    // Generate variant_at_path match arms
    let variant_at_path_arms: Vec<TokenStream> = variant_idents
        .iter()
        .zip(variant_names.iter())
        .map(|(ident, serde_name)| {
            let has_data = variants_with_data.iter().any(|(v, _, _)| v.ident == *ident);
            if has_data {
                quote! {
                    Self::#ident(_) => {
                        let mut s = #krate::__macro_support::heapless::String::<32>::new();
                        let _ = s.push_str(#serde_name);
                        Some(s)
                    }
                }
            } else {
                quote! {
                    Self::#ident => {
                        let mut s = #krate::__macro_support::heapless::String::<32>::new();
                        let _ = s.push_str(#serde_name);
                        Some(s)
                    }
                }
            }
        })
        .collect();

    // Build desired_cleanup match arms for each variant
    let desired_cleanup_code = if inactive_variant_field_nulls.is_empty() {
        // No data variants — no fields to clean up, use default impl
        TokenStream::new()
    } else {
        // For each variant, compute which other data variants' fields to null
        let cleanup_arms: Vec<TokenStream> = variant_idents
            .iter()
            .map(|variant_ident| {
                let has_data = variants_with_data
                    .iter()
                    .any(|(v, _, _)| v.ident == *variant_ident);

                // Collect FIELD_NAMES references for all OTHER data variants
                let null_field_refs: Vec<TokenStream> = inactive_variant_field_nulls
                    .iter()
                    .filter(|(other_ident, _)| other_ident != variant_ident)
                    .map(|(_, inner_ty)| {
                        quote! {
                            <<#inner_ty as #krate::shadows::ShadowNode>::Reported as #krate::shadows::ReportedFields>::FIELD_NAMES
                        }
                    })
                    .collect();

                if null_field_refs.is_empty() {
                    // This variant is the only data variant — nothing to null
                    if has_data {
                        quote! {
                            Self::#variant_ident(_) => {
                                return None;
                            }
                        }
                    } else {
                        quote! {
                            Self::#variant_ident => {
                                return None;
                            }
                        }
                    }
                } else if has_data {
                    quote! {
                        Self::#variant_ident(_) => {
                            const F: &[&[&str]] = &[
                                #(#null_field_refs),*
                            ];
                            F
                        }
                    }
                } else {
                    quote! {
                        Self::#variant_ident => {
                            const F: &[&[&str]] = &[
                                #(#null_field_refs),*
                            ];
                            F
                        }
                    }
                }
            })
            .collect();

        quote! {
            fn desired_cleanup(&self, delta: &Self::Delta) -> Option<Self::Delta> {
                if delta.mode.has_value() {
                    let null_fields = match self {
                        #(#cleanup_arms)*
                    };
                    Some(Self::Delta {
                        mode: if delta.mode.is_fallback() {
                            delta.mode.clone()
                        } else {
                            #krate::shadows::DeltaMode::Absent
                        },
                        config: #krate::shadows::DeltaContent::NullFields(null_fields),
                    })
                } else {
                    None
                }
            }
        }
    };

    let shadow_node_impl = quote! {
        impl #krate::shadows::ShadowNode for #name {
            type Delta = #delta_name;
            type Reported = #reported_name;

            const SCHEMA_HASH: u64 = #schema_hash_const;

            fn parse_delta<R: #krate::shadows::VariantResolver>(
                json: &[u8],
                path: &str,
                resolver: &R,
            ) -> impl ::core::future::Future<Output = Result<Self::Delta, #krate::shadows::ParseError>> {
                async move {
                    // Scan JSON for tag and content fields
                    let scan = #krate::shadows::TaggedJsonScan::scan(json, #tag_key, #content_key)
                        .map_err(#krate::shadows::ParseError::Scan)?;

                    // Parse tag, tracking whether we fell back from an unknown variant
                    let (mode, is_fallback) = match scan.tag_str() {
                        Some(s) => match s.parse::<#variant_enum_name>() {
                            Ok(v) => (Some(v), false),
                            #unknown_tag_arm
                        },
                        None => {
                            // Missing tag — normal resolver fallback (not unknown)
                            (resolver.resolve(path).await
                                .and_then(|s| s.parse::<#variant_enum_name>().ok()), false)
                        }
                    };

                    // Parse config content using async parse_delta
                    let config = match (mode, scan.content_bytes()) {
                        #(#parse_delta_config_arms)*
                        // Unit variant with content (ignore), variant without content, or no mode
                        _ => None,
                    };

                    // Wrap mode into DeltaMode
                    let delta_mode = match (mode, is_fallback) {
                        (Some(v), true) => #krate::shadows::DeltaMode::Fallback(v),
                        (Some(v), false) => #krate::shadows::DeltaMode::Known(v),
                        (None, _) => #krate::shadows::DeltaMode::Absent,
                    };

                    Ok(#delta_name { mode: delta_mode, config: config.into() })
                }
            }

            fn apply_delta(&mut self, delta: &Self::Delta) {
                // Handle mode (variant switch)
                if let Some(new_mode) = delta.mode.as_value() {
                    match new_mode {
                        #(#mode_switch_arms)*
                    }
                }

                // Handle config (variant content)
                #config_apply_code
            }

            fn variant_at_path(&self, path: &str) -> Option<#krate::__macro_support::heapless::String<32>> {
                // Only match empty path (this level) or exact field path
                if path.is_empty() {
                    match self {
                        #(#variant_at_path_arms)*
                    }
                } else {
                    None
                }
            }

            fn into_reported(&self) -> Self::Reported {
                match self {
                    #(#into_reported_arms)*
                }
            }

            fn into_delta(&self) -> Self::Delta {
                match self {
                    #(#into_delta_arms)*
                }
            }

            fn into_partial_reported(&self, delta: &Self::Delta) -> Self::Reported {
                // For adjacently-tagged enums, always report full variant state
                // (the enum is the atomic unit - you can't partially report it)
                let _ = delta; // delta is used to get inner delta for newtype variants
                match self {
                    #(#into_partial_reported_arms)*
                }
            }

            #desired_cleanup_code
        }
    };

    // KVPersist impl (only generated when kv_persist feature is enabled)
    #[cfg(feature = "kv_persist")]
    let kv_persist_impl = {
        // Collect KV-specific codegen by iterating over variants again
        let mut load_from_kv_variant_arms = Vec::new();
        let mut persist_to_kv_variant_arms = Vec::new();
        let mut persist_delta_mode_arms = Vec::new();
        let mut persist_delta_config_arms = Vec::new();
        let mut is_valid_key_arms = Vec::new();
        let mut is_valid_prefix_arms = Vec::new();
        let mut field_count_items: Vec<TokenStream> = Vec::new();
        let mut max_key_len_items = Vec::new();
        let mut variant_name_arms_kv = Vec::new();

        let variant_key_len = VARIANT_KEY_PATH.len();

        for (variant, serde_name) in variants.iter().zip(variant_names.iter()) {
            let variant_ident = &variant.ident;

            match &variant.fields {
                Fields::Unit => {
                    variant_name_arms_kv.push(quote! {
                        Self::#variant_ident => #serde_name,
                    });

                    load_from_kv_variant_arms.push(quote! {
                        #serde_name => {
                            *self = Self::#variant_ident;
                        }
                    });

                    persist_to_kv_variant_arms.push(quote! {
                        Self::#variant_ident => {
                            // No inner fields to persist
                        }
                    });

                    persist_delta_mode_arms.push(quote! {
                        #variant_enum_name::#variant_ident => {
                            kv.store(key_buf.as_str(), #serde_name.as_bytes()).await.map_err(#krate::shadows::KvError::Kv)?;
                        }
                    });
                }
                Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                    let inner_ty = &fields.unnamed[0].ty;
                    let variant_path = format!("/{}", serde_name);
                    let variant_path_len = variant_path.len();

                    max_key_len_items.push(quote! { #variant_path_len + <#inner_ty as #krate::shadows::KVPersist>::MAX_KEY_LEN });

                    variant_name_arms_kv.push(quote! {
                        Self::#variant_ident(_) => #serde_name,
                    });

                    load_from_kv_variant_arms.push(kv_codegen::enum_variant_load_arm(
                        krate,
                        &variant_path,
                        serde_name,
                        variant_ident,
                        inner_ty,
                    ));

                    persist_to_kv_variant_arms.push(kv_codegen::enum_variant_persist_arm(
                        krate,
                        &variant_path,
                        variant_ident,
                        inner_ty,
                    ));

                    persist_delta_mode_arms.push(quote! {
                        #variant_enum_name::#variant_ident => {
                            kv.store(key_buf.as_str(), #serde_name.as_bytes()).await.map_err(#krate::shadows::KvError::Kv)?;
                        }
                    });

                    persist_delta_config_arms.push(quote! {
                        #delta_config_name::#variant_ident(ref inner_delta) => {
                            let __saved_len = key_buf.len();
                            let _ = key_buf.push_str(#variant_path);
                            <#inner_ty as #krate::shadows::KVPersist>::persist_delta::<K, KEY_LEN>(inner_delta, kv, key_buf).await?;
                            key_buf.truncate(__saved_len);
                        }
                    });

                    is_valid_key_arms.push(kv_codegen::nested_is_valid_key(
                        krate,
                        &variant_path,
                        inner_ty,
                    ));

                    is_valid_prefix_arms.push(kv_codegen::nested_is_valid_prefix(
                        krate,
                        &variant_path,
                        inner_ty,
                    ));

                    field_count_items.push(kv_codegen::nested_field_count(krate, inner_ty));
                }
                _ => {}
            }
        }

        // Build const expressions
        // Adjacently-tagged enums use a fixed 128-byte buffer for _variant names, not ValueBuf.
        // Inner variant types bring their own ValueBuf.
        let max_key_len_expr =
            build_max_key_len_expr(max_key_len_items, quote! { #variant_key_len });

        // Generate method bodies using shared helpers
        let load_from_kv_body =
            kv_codegen::enum_load_from_kv_body(krate, &load_from_kv_variant_arms);
        let persist_to_kv_body = kv_codegen::enum_persist_to_kv_body(
            krate,
            &variant_name_arms_kv,
            &persist_to_kv_variant_arms,
        );
        let is_valid_key_body = kv_codegen::enum_is_valid_key_body(krate, &is_valid_key_arms);
        let is_valid_prefix_body = kv_codegen::enum_is_valid_prefix_body(&is_valid_prefix_arms);
        let field_count_expr = kv_codegen::enum_field_count_expr(&field_count_items);

        quote! {
            impl #krate::shadows::KVPersist for #name {
                const MAX_KEY_LEN: usize = #max_key_len_expr;
                // Adjacently-tagged enums don't directly serialize values — variant name uses
                // fixed 128-byte buffer, inner types bring their own ValueBuf
                type ValueBuf = [u8; 0];
                fn zero_value_buf() -> Self::ValueBuf { [] }

                fn migration_sources(_field_path: &str) -> &'static [#krate::shadows::MigrationSource] {
                    &[]
                }

                fn all_migration_keys() -> impl Iterator<Item = &'static str> {
                    core::iter::empty()
                }

                fn apply_field_default(&mut self, _field_path: &str) -> bool {
                    false
                }

                fn load_from_kv<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &mut self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<#krate::shadows::LoadFieldResult, #krate::shadows::KvError<K::Error>>> {
                    #load_from_kv_body
                }

                fn load_from_kv_with_migration<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &mut self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<#krate::shadows::LoadFieldResult, #krate::shadows::KvError<K::Error>>> {
                    // Adjacently-tagged enums don't have migration support at this level
                    self.load_from_kv::<K, KEY_LEN>(key_buf, kv)
                }

                fn persist_to_kv<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<K::Error>>> {
                    #persist_to_kv_body
                }

                fn persist_delta<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    delta: &Self::Delta,
                    kv: &K,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<K::Error>>> {
                    async move {
                        // Handle mode (variant switch) - only write if mode has a value
                        if let Some(new_mode) = delta.mode.as_value() {
                            let __saved_len = key_buf.len();
                            let _ = key_buf.push_str(#VARIANT_KEY_PATH);
                            match new_mode {
                                #(#persist_delta_mode_arms)*
                            }
                            key_buf.truncate(__saved_len);
                        }

                        // Handle config (variant content)
                        if let #krate::shadows::DeltaContent::Value(ref config) = delta.config {
                            match config {
                                #(#persist_delta_config_arms)*
                            }
                        }

                        Ok(())
                    }
                }

                const FIELD_COUNT: usize = #field_count_expr;

                fn is_valid_key(rel_key: &str) -> bool {
                    #is_valid_key_body
                }

                fn is_valid_prefix(rel_key: &str) -> bool {
                    #is_valid_prefix_body
                }
            }
        }
    };

    #[cfg(not(feature = "kv_persist"))]
    let kv_persist_impl = quote! {};

    // Combine ShadowNode and KVPersist impls
    let shadow_node_impl = quote! {
        #shadow_node_impl
        #kv_persist_impl
    };

    // =========================================================================
    // 6. Generate ReportedFields Implementation
    // =========================================================================
    // Must mirror the State enum's `persist_to_kv` layout (`/_variant` + active
    // variant) so a nested adjacently-tagged `report_only(persist)` enum round-trips
    // against `load_from_kv` — otherwise a whole-enum blob, which can't.
    #[cfg(not(feature = "kv_persist"))]
    let persist_reported_kv_method = quote! {};
    #[cfg(feature = "kv_persist")]
    let persist_reported_kv_method = {
        let mut variant_name_arms = Vec::new();
        let mut inner_persist_arms = Vec::new();
        let mut nested_report_only_arms = Vec::new();
        for (variant, serde_name) in variants.iter().zip(variant_names.iter()) {
            let variant_ident = &variant.ident;
            match &variant.fields {
                Fields::Unit => {
                    variant_name_arms
                        .push(quote! { #reported_name::#variant_ident => #serde_name, });
                    inner_persist_arms.push(quote! { #reported_name::#variant_ident => {} });
                    nested_report_only_arms.push(quote! { #reported_name::#variant_ident => {} });
                }
                Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                    let variant_path = format!("/{}", serde_name);
                    variant_name_arms
                        .push(quote! { #reported_name::#variant_ident(_) => #serde_name, });
                    inner_persist_arms.push(quote! {
                        #reported_name::#variant_ident(ref __inner) => {
                            let __saved_len = __key_buf.len();
                            let _ = __key_buf.push_str(#variant_path);
                            #krate::shadows::ReportedFields::persist_reported_kv(__inner, __key_buf, __kv).await?;
                            __key_buf.truncate(__saved_len);
                        }
                    });
                    nested_report_only_arms.push(quote! {
                        #reported_name::#variant_ident(ref __inner) => {
                            let __saved_len = __key_buf.len();
                            let _ = __key_buf.push_str(#variant_path);
                            #krate::shadows::ReportedFields::persist_nested_report_only(__inner, __key_buf, __kv).await?;
                            __key_buf.truncate(__saved_len);
                        }
                    });
                }
                _ => {}
            }
        }
        quote! {
            fn persist_nested_report_only<__K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                &self,
                __key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                __kv: &__K,
            ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<__K::Error>>> {
                async move {
                    match self {
                        #(#nested_report_only_arms)*
                    }
                    Ok(())
                }
            }

            fn persist_reported_kv<__K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                &self,
                __key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                __kv: &__K,
            ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<__K::Error>>> {
                async move {
                    let __saved_len = __key_buf.len();
                    let _ = __key_buf.push_str(#VARIANT_KEY_PATH);
                    let __variant_name: &str = match self {
                        #(#variant_name_arms)*
                    };
                    __kv.store(__key_buf.as_str(), __variant_name.as_bytes())
                        .await
                        .map_err(#krate::shadows::KvError::Kv)?;
                    __key_buf.truncate(__saved_len);
                    match self {
                        #(#inner_persist_arms)*
                    }
                    Ok(())
                }
            }
        }
    };

    let reported_union_fields_impl = quote! {
        impl #krate::shadows::ReportedFields for #reported_name {
            const FIELD_NAMES: &'static [&'static str] = &[#tag_key];

            fn serialize_into_map<S: ::serde::ser::SerializeMap>(
                &self,
                _map: &mut S,
            ) -> Result<(), S::Error> {
                // Adjacently-tagged enums serialize via their custom Serialize impl
                Ok(())
            }

            #persist_reported_kv_method
        }

        impl #krate::shadows::ReportedDiff for #reported_name {
            fn diff(&mut self, old: &Self) -> bool {
                if ::core::mem::discriminant(self) != ::core::mem::discriminant(old) {
                    return true;
                }
                match (self, old) {
                    #(#reported_diff_arms)*
                    _ => false,
                }
            }
        }
    };

    Ok(CodegenOutput {
        delta_type,
        reported_type,
        shadow_node_impl,
        reported_union_fields_impl,
        builder_impl: TokenStream::new(),
    })
}
