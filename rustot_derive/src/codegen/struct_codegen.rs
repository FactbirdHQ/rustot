//! Code generation for struct types
//!
//! This module generates the `ShadowNode` and `KVPersist` implementations for struct types.
//!
//! # Field Classification: Leaf vs Nested
//!
//! Each field in a struct is classified as either a **leaf** or **nested** field.
//! This classification fundamentally affects code generation:
//!
//! ## Leaf Fields
//!
//! A field is a leaf if **any** of these conditions hold:
//! - `#[shadow_attr(opaque)]` - explicitly marks the field as opaque
//! - `#[shadow_attr(migrate_from = "...")]` - has migration sources
//!
//! Leaf fields are treated as atomic values:
//! - **Delta type**: `Option<FieldType>` (the field's own type wrapped in Option)
//! - **Reported type**: `Option<FieldType>`
//! - **KV storage**: Single key `/field_name` storing the serialized value
//! - **Schema hash**: Hashes field name + type name
//!
//! **Why migrations imply leaf**: Migration logic operates on the raw serialized bytes,
//! applying optional conversion functions. This only makes sense for atomic values,
//! not for nested structures that delegate to their own KV paths.
//!
//! ## Nested Fields
//!
//! Fields without `opaque` or `migrate_from` are nested. They must implement `ShadowNode`:
//! - **Delta type**: `Option<<FieldType as ShadowNode>::Delta>`
//! - **Reported type**: `Option<<FieldType as ShadowNode>::Reported>`
//! - **KV storage**: Delegates to inner type with prefix `/field_name`
//! - **Schema hash**: Hashes field name + inner type's `SCHEMA_HASH`
//!
//! # Other Field Attributes
//!
//! - `#[shadow_attr(report_only)]`: Field is excluded from the original struct and Delta type.
//!   It only appears in the Reported type. It will always be `None` in partial reported.
//! - `#[shadow_attr(default = ...)]`: Custom default value when KV key is missing.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, Ident};

#[cfg(feature = "kv_persist")]
use crate::attr::DefaultValue;
use crate::attr::{get_serde_rename, FieldAttrs};

#[cfg(feature = "kv_persist")]
use super::helpers::build_const_max_expr;
#[cfg(feature = "kv_persist")]
use super::kv_codegen;
use super::CodegenOutput;

/// All generated code fragments for a single struct field (ShadowNode only).
///
/// This struct captures the complete output of processing one field,
/// making it easier to understand what code is generated for each field.
/// KVPersist codegen is handled separately in a cfg-gated block.
#[allow(dead_code)]
struct FieldCodegen {
    /// The serde field name (for FIELD_NAMES constant)
    serde_name: String,

    /// Delta struct field definition (None if report_only)
    delta_field: Option<TokenStream>,
    /// Reported struct field definition
    reported_field: TokenStream,

    /// apply_delta() arm (None if report_only)
    apply_delta_arm: Option<TokenStream>,
    /// into_partial_reported() field assignment
    into_partial_reported_arm: TokenStream,
    /// SCHEMA_HASH computation code
    schema_hash_code: TokenStream,
    /// ReportedFields::serialize_into_map arm
    reported_serialize_arm: TokenStream,
    /// variant_at_path() delegation arm (None for leaf fields)
    variant_at_path_arm: Option<TokenStream>,

    /// Field name for parse_delta (None if report_only)
    parse_delta_field_name: Option<String>,
    /// parse_delta() field parsing arm (None if report_only)
    parse_delta_arm: Option<TokenStream>,

    /// into_reported() field assignment (for ShadowNode impl)
    into_reported_arm: TokenStream,

    /// into_delta() field assignment (None for report_only fields)
    into_delta_arm: Option<TokenStream>,

    /// desired_cleanup() delegation arm (None for leaf and report_only fields)
    desired_cleanup_arm: Option<TokenStream>,

    /// Builder parameter for desired() (None if report_only)
    desired_builder_param: Option<TokenStream>,
    /// Builder field assignment for desired() (None if report_only)
    desired_builder_assign: Option<TokenStream>,
    /// Builder parameter for reported()
    reported_builder_param: TokenStream,
    /// Builder field assignment for reported()
    reported_builder_assign: TokenStream,

    /// ReportedDiff::diff() arm for this field
    reported_diff_arm: TokenStream,

    /// persist_report_only() arm: writes a report_only(persist) field, or walks
    /// into a child node for nested ones (None otherwise)
    persist_report_only_arm: Option<TokenStream>,
    /// persist_reported_kv() arm — every field in the KV layout (None for transient report_only)
    persist_reported_kv_arm: Option<TokenStream>,

    /// Whether this field is flattened
    is_flatten: bool,
    /// parse_delta() match arm body for ObjectScanner-based parsing (None if report_only or flatten)
    parse_delta_match_arm: Option<TokenStream>,
}

/// Process a single struct field and generate all code fragments.
///
/// # Leaf vs Nested fields
///
/// A field is considered a "leaf" if either:
/// - It has the `#[shadow_attr(opaque)]` attribute, OR
/// - It has migration sources via `#[shadow_attr(migrate_from = ...)]`
///
/// Leaf fields are serialized directly as their type. Nested fields delegate
/// to their inner ShadowNode implementation for Delta/Reported types and
/// KV operations.
/// A skip-`None` KV-persist arm for one `Reported` field. Must mirror the State
/// `persist_to_kv` key layout exactly, or `load_from_kv` can't read it back.
/// Expects `self` = the `Reported` struct, with `__key_buf`/`__kv` in scope.
fn reported_persist_arm(
    krate: &TokenStream,
    serde_name: &str,
    field_name: &syn::Ident,
    field_ty: &syn::Type,
    is_leaf: bool,
    attrs: &FieldAttrs,
) -> TokenStream {
    let field_kv_path = format!("/{}", serde_name);
    if is_leaf {
        let buf_size = if let Some(explicit_size) = attrs.opaque_max_size() {
            quote! { #explicit_size }
        } else {
            quote! {
                <#field_ty as #krate::__macro_support::postcard::experimental::max_size::MaxSize>::POSTCARD_MAX_SIZE
            }
        };
        quote! {
            if let Some(ref val) = self.#field_name {
                let __saved_len = __key_buf.len();
                let _ = __key_buf.push_str(#field_kv_path);
                let mut __buf = [0u8; #buf_size];
                let bytes = #krate::__macro_support::postcard::to_slice(val, &mut __buf)
                    .map_err(|_| #krate::shadows::KvError::Serialization)?;
                __kv.store(__key_buf.as_str(), bytes).await.map_err(#krate::shadows::KvError::Kv)?;
                __key_buf.truncate(__saved_len);
            }
        }
    } else {
        quote! {
            if let Some(ref val) = self.#field_name {
                let __saved_len = __key_buf.len();
                let _ = __key_buf.push_str(#field_kv_path);
                #krate::shadows::ReportedFields::persist_reported_kv(val, __key_buf, __kv).await?;
                __key_buf.truncate(__saved_len);
            }
        }
    }
}

fn process_field(field: &syn::Field, krate: &TokenStream) -> syn::Result<FieldCodegen> {
    let field_name = field.ident.as_ref().unwrap();
    let field_ty = &field.ty;
    let attrs = FieldAttrs::from_attrs(&field.attrs);

    let serde_name = get_serde_rename(&field.attrs).unwrap_or_else(|| field_name.to_string());
    let _field_path = format!("/{}", serde_name);

    // Validate flatten constraints
    #[cfg(not(feature = "std"))]
    if attrs.is_flatten() {
        return Err(syn::Error::new_spanned(
            field,
            "#[shadow_attr(flatten)] requires the `std` feature to be enabled",
        ));
    }

    if attrs.is_flatten() && attrs.is_opaque() {
        return Err(syn::Error::new_spanned(
            field,
            "#[shadow_attr(flatten)] and #[shadow_attr(opaque)] are mutually exclusive",
        ));
    }

    // A field is a "leaf" (direct KV storage) if it's opaque OR has migrations.
    // Fields with migrations must be leaves because migration logic operates on
    // the serialized value directly.
    let has_migration = !attrs.migrate_from().is_empty();
    let is_leaf = attrs.is_opaque() || has_migration;
    let is_flatten = attrs.is_flatten();

    // Filter out shadow_attr from forwarded attributes
    let filtered_attrs: Vec<_> = field
        .attrs
        .iter()
        .filter(|a| !a.path().is_ident("shadow_attr"))
        .collect();

    // --- Delta field ---
    let delta_field = if attrs.is_report_only() {
        None
    } else if is_leaf {
        Some(quote! {
            #(#filtered_attrs)*
            #[serde(skip_serializing_if = "Option::is_none")]
            pub #field_name: Option<#field_ty>,
        })
    } else {
        let delta_field_ty = quote! { <#field_ty as #krate::shadows::ShadowNode>::Delta };
        let serde_attr = if is_flatten {
            quote! { #[serde(flatten, skip_serializing_if = "Option::is_none")] }
        } else {
            quote! { #[serde(skip_serializing_if = "Option::is_none")] }
        };
        Some(quote! {
            #(#filtered_attrs)*
            #serde_attr
            pub #field_name: Option<#delta_field_ty>,
        })
    };

    // --- Reported field ---
    let reported_field = if is_leaf {
        quote! {
            #(#filtered_attrs)*
            #[serde(skip_serializing_if = "Option::is_none")]
            pub #field_name: Option<#field_ty>,
        }
    } else {
        let reported_field_ty = quote! { <#field_ty as #krate::shadows::ShadowNode>::Reported };
        let serde_attr = if is_flatten {
            quote! { #[serde(flatten, skip_serializing_if = "Option::is_none")] }
        } else {
            quote! { #[serde(skip_serializing_if = "Option::is_none")] }
        };
        quote! {
            #(#filtered_attrs)*
            #serde_attr
            pub #field_name: Option<#reported_field_ty>,
        }
    };

    // --- apply_delta arm ---
    let apply_delta_arm = if attrs.is_report_only() {
        None
    } else if is_leaf {
        Some(quote! {
            if let Some(ref val) = delta.#field_name {
                self.#field_name = val.clone();
            }
        })
    } else {
        Some(quote! {
            if let Some(ref inner_delta) = delta.#field_name {
                self.#field_name.apply_delta(inner_delta);
            }
        })
    };

    // --- into_partial_reported arm ---
    let into_partial_reported_arm = if attrs.is_report_only() {
        quote! { #field_name: None, }
    } else if is_leaf {
        quote! {
            #field_name: if delta.#field_name.is_some() {
                Some(self.#field_name.clone())
            } else {
                None
            },
        }
    } else {
        quote! {
            #field_name: if let Some(ref inner_delta) = delta.#field_name {
                Some(self.#field_name.into_partial_reported(inner_delta))
            } else {
                None
            },
        }
    };

    // --- Schema hash code ---
    // Transient report_only fields are excluded from the schema hash since they
    // are not persisted to KV — changing them should not trigger a schema migration.
    // report_only(persist) fields ARE included since they are persisted.
    let schema_hash_code = if attrs.is_report_only() && !attrs.is_report_only_persist() {
        quote! {}
    } else {
        let field_name_bytes = serde_name.as_bytes();
        if is_leaf {
            let ty_name = quote!(#field_ty).to_string();
            let ty_bytes = ty_name.as_bytes();
            quote! {
                h = #krate::shadows::fnv1a_bytes(h, &[#(#field_name_bytes),*]);
                h = #krate::shadows::fnv1a_bytes(h, &[#(#ty_bytes),*]);
            }
        } else {
            quote! {
                h = #krate::shadows::fnv1a_bytes(h, &[#(#field_name_bytes),*]);
                h = #krate::shadows::fnv1a_u64(h, <#field_ty as #krate::shadows::ShadowNode>::SCHEMA_HASH);
            }
        }
    };

    // --- reported serialize arm ---
    let reported_serialize_arm = if is_flatten {
        quote! {
            if let Some(ref val) = self.#field_name {
                #krate::shadows::ReportedFields::serialize_into_map(val, map)?;
            }
        }
    } else {
        quote! {
            if let Some(ref val) = self.#field_name {
                map.serialize_entry(#serde_name, val)?;
            }
        }
    };

    // --- parse_delta ---
    let (parse_delta_field_name, parse_delta_arm) = if attrs.is_report_only() {
        (None, None)
    } else if is_leaf {
        (
            Some(serde_name.clone()),
            Some(quote! {
                if let Some(field_bytes) = scanner.field_bytes(#serde_name) {
                    delta.#field_name = Some(
                        #krate::__macro_support::serde_json_core::from_slice(field_bytes)
                            .map(|(v, _)| v)
                            .map_err(|_| #krate::shadows::ParseError::Deserialize)?
                    );
                }
            }),
        )
    } else {
        (
            Some(serde_name.clone()),
            Some(quote! {
                if let Some(field_bytes) = scanner.field_bytes(#serde_name) {
                    let mut nested_path: #krate::__macro_support::heapless::String<64> = #krate::__macro_support::heapless::String::new();
                    let _ = nested_path.push_str(path);
                    if !path.is_empty() {
                        let _ = nested_path.push('/');
                    }
                    let _ = nested_path.push_str(#serde_name);
                    delta.#field_name = Some(
                        <#field_ty as #krate::shadows::ShadowNode>::parse_delta(
                            field_bytes,
                            &nested_path,
                            resolver
                        ).await?
                    );
                }
            }),
        )
    };

    // --- into_reported arm ---
    // Transient report_only: None (set separately via reported builder).
    // report_only(persist): populated from self (persisted state has the value).
    let into_reported_arm = if attrs.is_report_only() && !attrs.is_report_only_persist() {
        quote! { #field_name: None, }
    } else if is_leaf {
        quote! { #field_name: Some(self.#field_name.clone()), }
    } else {
        quote! { #field_name: Some(#krate::shadows::ShadowNode::into_reported(&self.#field_name)), }
    };

    // --- into_delta arm (report_only fields are not in Delta, so no arm needed) ---
    let into_delta_arm = if attrs.is_report_only() {
        None
    } else if is_leaf {
        Some(quote! { #field_name: Some(self.#field_name.clone()), })
    } else {
        Some(
            quote! { #field_name: Some(#krate::shadows::ShadowNode::into_delta(&self.#field_name)), },
        )
    };

    // --- desired_cleanup arm (only for non-report_only nested fields) ---
    let desired_cleanup_arm = if attrs.is_report_only() || is_leaf {
        None
    } else {
        Some(quote! {
            if let Some(ref inner_delta) = delta.#field_name {
                if let Some(inner_cleanup) = self.#field_name.desired_cleanup(inner_delta) {
                    cleanup.#field_name = Some(inner_cleanup);
                    has_cleanup = true;
                }
            }
        })
    };

    // --- variant_at_path arm (only for non-report_only, non-flatten nested fields) ---
    let variant_at_path_arm = if attrs.is_report_only() || is_leaf || is_flatten {
        None
    } else {
        let field_prefix = format!("{}/", serde_name);
        Some(quote! {
            if let Some(rest) = path.strip_prefix(#field_prefix) {
                if let Some(v) = <#field_ty as #krate::shadows::ShadowNode>::variant_at_path(&self.#field_name, rest) {
                    return Some(v);
                }
            } else if path == #serde_name {
                if let Some(v) = <#field_ty as #krate::shadows::ShadowNode>::variant_at_path(&self.#field_name, "") {
                    return Some(v);
                }
            }
        })
    };

    // --- Builder parameters for desired() ---
    let desired_builder_param = if attrs.is_report_only() {
        None
    } else if is_leaf {
        Some(quote! { #field_name: Option<#field_ty>, })
    } else {
        let delta_ty = quote! { <#field_ty as #krate::shadows::ShadowNode>::Delta };
        Some(quote! { #[builder(into)] #field_name: Option<#delta_ty>, })
    };

    let desired_builder_assign = if attrs.is_report_only() {
        None
    } else {
        Some(quote! { #field_name, })
    };

    // --- Builder parameters for reported() ---
    let reported_builder_param = if is_leaf {
        quote! { #field_name: Option<#field_ty>, }
    } else {
        let reported_ty = quote! { <#field_ty as #krate::shadows::ShadowNode>::Reported };
        quote! { #[builder(into)] #field_name: Option<#reported_ty>, }
    };

    let reported_builder_assign = quote! { #field_name, };

    // --- ReportedDiff arm ---
    let reported_diff_arm = if is_leaf {
        // Leaf fields use PartialEq directly — no ReportedDiff bound needed
        quote! {
            {
                let changed = match (&self.#field_name, &old.#field_name) {
                    (Some(a), Some(b)) => a != b,
                    (Some(_), _) => true,
                    _ => false,
                };
                if changed {
                    has_changes = true;
                } else {
                    self.#field_name = None;
                }
            }
        }
    } else {
        // Nested fields use ReportedDiff for recursive diff
        quote! {
            match (&mut self.#field_name, &old.#field_name) {
                (Some(new_val), Some(old_val)) => {
                    if #krate::shadows::ReportedDiff::diff(new_val, old_val) {
                        has_changes = true;
                    } else {
                        self.#field_name = None;
                    }
                }
                (Some(_), _) => has_changes = true,
                _ => {}
            }
        }
    };

    // --- parse_delta match arm for ObjectScanner-based parsing (used when struct has flatten) ---
    let parse_delta_match_arm = if attrs.is_report_only() || is_flatten {
        None
    } else if is_leaf {
        Some(quote! {
            delta.#field_name = Some(
                #krate::__macro_support::serde_json_core::from_slice(__value_bytes)
                    .map(|(v, _)| v)
                    .map_err(|_| #krate::shadows::ParseError::Deserialize)?
            );
        })
    } else {
        Some(quote! {
            {
                let mut nested_path: #krate::__macro_support::heapless::String<64> = #krate::__macro_support::heapless::String::new();
                let _ = nested_path.push_str(path);
                if !path.is_empty() {
                    let _ = nested_path.push('/');
                }
                let _ = nested_path.push_str(#serde_name);
                delta.#field_name = Some(
                    <#field_ty as #krate::shadows::ShadowNode>::parse_delta(
                        __value_bytes,
                        &nested_path,
                        resolver
                    ).await?
                );
            }
        })
    };

    // Skip-`None` persist over the partial `Reported`: a `None` field keeps its
    // prior KV value, so a partial report merges with prior state at load. Replaces
    // the old whole-value blob, which couldn't round-trip a nested `#[shadow_node]`
    // against the decomposed `load_from_kv`.
    let reported_persist_arm =
        reported_persist_arm(krate, &serde_name, field_name, field_ty, is_leaf, &attrs);
    // Entry point: `report_only(persist)` fields, plus a walk into child nodes
    // so a nested one (e.g. inside a map entry) is saved too.
    let persist_report_only_arm = if attrs.is_report_only_persist() {
        Some(reported_persist_arm.clone())
    } else if attrs.is_report_only() || is_leaf || is_flatten {
        None
    } else {
        let field_kv_path = format!("/{}", serde_name);
        Some(quote! {
            if let Some(ref val) = self.#field_name {
                let __saved_len = __key_buf.len();
                let _ = __key_buf.push_str(#field_kv_path);
                #krate::shadows::ReportedFields::persist_nested_report_only(val, __key_buf, __kv).await?;
                __key_buf.truncate(__saved_len);
            }
        })
    };
    // Recursive walker: every field in the KV layout (all but transient report_only).
    let persist_reported_kv_arm = if attrs.is_report_only() && !attrs.is_report_only_persist() {
        None
    } else {
        Some(reported_persist_arm)
    };

    Ok(FieldCodegen {
        serde_name,
        delta_field,
        reported_field,
        apply_delta_arm,
        into_partial_reported_arm,
        schema_hash_code,
        reported_serialize_arm,
        variant_at_path_arm,
        parse_delta_field_name,
        parse_delta_arm,
        into_reported_arm,
        into_delta_arm,
        desired_cleanup_arm,
        desired_builder_param,
        desired_builder_assign,
        reported_builder_param,
        reported_builder_assign,
        reported_diff_arm,
        persist_report_only_arm,
        persist_reported_kv_arm,
        is_flatten,
        parse_delta_match_arm,
    })
}

/// Generate code for a struct type
pub(crate) fn generate_struct_code(
    input: &DeriveInput,
    delta_name: &Ident,
    reported_name: &Ident,
    krate: &TokenStream,
) -> syn::Result<CodegenOutput> {
    let name = &input.ident;
    let vis = &input.vis;

    let fields = match &input.data {
        Data::Struct(data) => &data.fields,
        _ => return Err(syn::Error::new_spanned(input, "expected struct")),
    };

    let named_fields = match fields {
        Fields::Named(f) => &f.named,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "only named fields are supported",
            ))
        }
    };

    // Process all fields and collect their codegen output
    let field_codegens: Vec<FieldCodegen> = named_fields
        .iter()
        .map(|field| process_field(field, krate))
        .collect::<syn::Result<Vec<_>>>()?;

    // Validate: at most one flatten field per struct
    let flatten_count = field_codegens.iter().filter(|f| f.is_flatten).count();
    if flatten_count > 1 {
        return Err(syn::Error::new_spanned(
            input,
            "at most one #[shadow_attr(flatten)] field is allowed per struct",
        ));
    }

    // Extract vectors from FieldCodegen structs
    // Exclude flattened fields from FIELD_NAMES (their keys are dynamic)
    let field_names: Vec<_> = field_codegens
        .iter()
        .filter(|f| !f.is_flatten)
        .map(|f| f.serde_name.clone())
        .collect();
    let delta_fields: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.delta_field.clone())
        .collect();
    let reported_fields: Vec<_> = field_codegens
        .iter()
        .map(|f| f.reported_field.clone())
        .collect();
    let apply_delta_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.apply_delta_arm.clone())
        .collect();
    let into_partial_reported_arms: Vec<_> = field_codegens
        .iter()
        .map(|f| f.into_partial_reported_arm.clone())
        .collect();
    let schema_hash_code: Vec<_> = field_codegens
        .iter()
        .map(|f| f.schema_hash_code.clone())
        .collect();
    let reported_serialize_arms: Vec<_> = field_codegens
        .iter()
        .map(|f| f.reported_serialize_arm.clone())
        .collect();
    let variant_at_path_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.variant_at_path_arm.clone())
        .collect();
    let parse_delta_field_names: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.parse_delta_field_name.clone())
        .collect();
    let parse_delta_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.parse_delta_arm.clone())
        .collect();
    let into_reported_arms: Vec<_> = field_codegens
        .iter()
        .map(|f| f.into_reported_arm.clone())
        .collect();
    let into_delta_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.into_delta_arm.clone())
        .collect();
    let desired_cleanup_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.desired_cleanup_arm.clone())
        .collect();
    let reported_diff_arms: Vec<_> = field_codegens
        .iter()
        .map(|f| f.reported_diff_arm.clone())
        .collect();
    let persist_report_only_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.persist_report_only_arm.clone())
        .collect();
    let persist_reported_kv_arms: Vec<_> = field_codegens
        .iter()
        .filter_map(|f| f.persist_reported_kv_arm.clone())
        .collect();

    // Generate Delta type - always use FieldScanner, no Deserialize needed
    let delta_type = quote! {
        #[derive(
            ::serde::Serialize,
            Clone,
            Default,
        )]
        #vis struct #delta_name {
            #(#delta_fields)*
        }
    };

    // Generate Reported type
    let reported_type = quote! {
        #[derive(::serde::Serialize, Clone, Default)]
        #vis struct #reported_name {
            #(#reported_fields)*
        }

        impl From<#name> for #reported_name {
            fn from(value: #name) -> Self {
                #krate::shadows::ShadowNode::into_reported(&value)
            }
        }
    };

    // Build SCHEMA_HASH const
    let schema_hash_const = quote! {
        {
            let mut h = #krate::shadows::FNV1A_INIT;
            #(#schema_hash_code)*
            h
        }
    };

    // Check if any non-report_only field is flattened (requires ObjectScanner-based parse_delta)
    let has_flatten_delta = field_codegens
        .iter()
        .any(|f| f.is_flatten && f.delta_field.is_some());

    // Generate parse_delta body
    let parse_delta_body = if has_flatten_delta {
        // ObjectScanner-based parse_delta: iterate all JSON entries, dispatch known
        // fields by name, collect remaining entries for the flattened field.
        let mut match_arms = Vec::new();
        let mut flatten_field_name = None;
        let mut flatten_field_ty = None;

        for (field, codegen) in named_fields.iter().zip(field_codegens.iter()) {
            if codegen.is_flatten && codegen.delta_field.is_some() {
                flatten_field_name = Some(field.ident.as_ref().unwrap());
                flatten_field_ty = Some(&field.ty);
            } else if let (Some(ref arm), Some(ref name)) = (
                &codegen.parse_delta_match_arm,
                &codegen.parse_delta_field_name,
            ) {
                match_arms.push(quote! { #name => { #arm } });
            }
        }

        let flatten_field_name = flatten_field_name.unwrap();
        let flatten_field_ty = flatten_field_ty.unwrap();

        quote! {
            if #krate::shadows::tag_scanner::ObjectScanner::is_null_or_empty(json) {
                return Ok(Self::Delta::default());
            }

            let mut __scanner = #krate::shadows::tag_scanner::ObjectScanner::new(json)
                .map_err(#krate::shadows::ParseError::Scan)?;
            let mut delta = Self::Delta::default();
            let mut __flatten_entries: Vec<(&[u8], &[u8])> = Vec::new();

            while let Some((__key_bytes, __value_bytes)) = __scanner.next_entry()
                .map_err(#krate::shadows::ParseError::Scan)?
            {
                let __key_str = core::str::from_utf8(&__key_bytes[1..__key_bytes.len()-1])
                    .map_err(|_| #krate::shadows::ParseError::Deserialize)?;

                match __key_str {
                    #(#match_arms)*
                    _ => {
                        __flatten_entries.push((__key_bytes, __value_bytes));
                    }
                }
            }

            if !__flatten_entries.is_empty() {
                let mut __fj: Vec<u8> = Vec::with_capacity(
                    __flatten_entries.iter().map(|(k, v)| k.len() + v.len() + 2).sum::<usize>() + 2
                );
                __fj.push(b'{');
                for (__i, (__k, __v)) in __flatten_entries.iter().enumerate() {
                    if __i > 0 { __fj.push(b','); }
                    __fj.extend_from_slice(__k);
                    __fj.push(b':');
                    __fj.extend_from_slice(__v);
                }
                __fj.push(b'}');

                delta.#flatten_field_name = Some(
                    <#flatten_field_ty as #krate::shadows::ShadowNode>::parse_delta(
                        &__fj,
                        path,
                        resolver
                    ).await?
                );
            }

            Ok(delta)
        }
    } else {
        // FieldScanner-based parse_delta (no flatten field)
        let field_name_strs: Vec<_> = parse_delta_field_names.iter().map(|s| s.as_str()).collect();
        quote! {
            let scanner = #krate::shadows::tag_scanner::FieldScanner::scan(json, &[#(#field_name_strs),*])
                .map_err(#krate::shadows::ParseError::Scan)?;

            let mut delta = Self::Delta::default();
            #(#parse_delta_arms)*
            Ok(delta)
        }
    };

    // Generate ShadowNode impl (always generated)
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
                    #parse_delta_body
                }
            }

            fn apply_delta(&mut self, delta: &Self::Delta) {
                #(#apply_delta_arms)*
            }

            fn variant_at_path(&self, path: &str) -> Option<#krate::__macro_support::heapless::String<32>> {
                #(#variant_at_path_arms)*
                None
            }

            fn into_reported(&self) -> Self::Reported {
                #reported_name {
                    #(#into_reported_arms)*
                }
            }

            fn into_delta(&self) -> Self::Delta {
                #delta_name {
                    #(#into_delta_arms)*
                }
            }

            fn into_partial_reported(&self, delta: &Self::Delta) -> Self::Reported {
                #reported_name {
                    #(#into_partial_reported_arms)*
                }
            }

            fn desired_cleanup(&self, delta: &Self::Delta) -> Option<Self::Delta> {
                let mut cleanup = Self::Delta::default();
                let mut has_cleanup = false;
                #(#desired_cleanup_arms)*
                if has_cleanup { Some(cleanup) } else { None }
            }
        }
    };

    // KVPersist impl (only generated when kv_persist feature is enabled)
    #[cfg(feature = "kv_persist")]
    let kv_persist_impl = {
        // Generate KV code by iterating over fields
        let mut migration_arms = Vec::new();
        let mut default_arms = Vec::new();
        let mut max_value_len_items = Vec::new();
        let mut max_key_len_items = Vec::new();
        let mut load_from_kv_arms = Vec::new();
        let mut load_from_kv_migration_arms = Vec::new();
        let mut persist_to_kv_arms = Vec::new();
        let mut persist_delta_arms = Vec::new();
        let mut is_valid_key_arms = Vec::new();
        let mut is_valid_prefix_arms = Vec::new();
        let mut field_count_items: Vec<TokenStream> = Vec::new();
        let mut all_migration_from_keys = Vec::new();
        let mut opaque_field_types = Vec::new();

        for field in named_fields {
            let field_name = field.ident.as_ref().unwrap();
            let field_ty = &field.ty;
            let attrs = FieldAttrs::from_attrs(&field.attrs);

            let serde_name =
                get_serde_rename(&field.attrs).unwrap_or_else(|| field_name.to_string());
            // Flatten fields have no key component in KV — their entries are
            // persisted at the parent's path (same as JSON flattening).
            let field_path = if attrs.is_flatten() {
                String::new()
            } else {
                format!("/{}", serde_name)
            };
            let field_path_len = field_path.len();

            let has_migration = !attrs.migrate_from().is_empty();
            let is_leaf = attrs.is_opaque() || has_migration;

            // ValueBuf sizing — only persisted leaf fields contribute.
            // Transient report_only fields are not persisted to KV.
            // report_only(persist) fields ARE persisted.
            if is_leaf && (!attrs.is_report_only() || attrs.is_report_only_persist()) {
                if let Some(explicit_size) = attrs.opaque_max_size() {
                    // Explicit max_size provided - use it directly
                    max_value_len_items.push(quote! { #explicit_size });
                } else {
                    // No explicit size - require MaxSize trait
                    max_value_len_items.push(quote! {
                        <#field_ty as #krate::__macro_support::postcard::experimental::max_size::MaxSize>::POSTCARD_MAX_SIZE
                    });
                }
            }
            // Nested fields are NOT included — they handle their own buffers via their own ValueBuf

            // Migration arm
            let migrate_from = attrs.migrate_from();
            if !migrate_from.is_empty() {
                let from_keys: Vec<_> = migrate_from.iter().collect();
                all_migration_from_keys.extend(migrate_from.iter().cloned());
                let convert_expr = if let Some(convert) = attrs.migrate_convert() {
                    quote! { Some(#convert) }
                } else {
                    quote! { None }
                };
                migration_arms.push(quote! {
                    #field_path => {
                        const SOURCES: &[#krate::shadows::MigrationSource] = &[
                            #(#krate::shadows::MigrationSource {
                                key: #from_keys,
                                convert: #convert_expr,
                            }),*
                        ];
                        SOURCES
                    }
                });
            }

            // Default arm
            if let Some(default_val) = &attrs.default_value {
                let value_expr = match default_val {
                    DefaultValue::Literal(lit) => quote! { #lit },
                    DefaultValue::Function(path) => quote! { #path() },
                };
                default_arms.push(quote! {
                    #field_path => {
                        self.#field_name = #value_expr;
                        true
                    }
                });
            }

            // Opaque field types that need MaxSize bound (no explicit max_size, persisted)
            if attrs.is_opaque()
                && attrs.opaque_max_size().is_none()
                && (!attrs.is_report_only() || attrs.is_report_only_persist())
            {
                opaque_field_types.push(field_ty.clone());
            }

            // KV operations (leaf vs nested)
            // Transient report_only fields are completely skipped.
            // report_only(persist) fields are included in KV operations EXCEPT
            // persist_delta (field is not in the Delta struct — can't read from delta).
            if attrs.is_report_only() && !attrs.is_report_only_persist() {
                // No KV operations for transient report_only fields
            } else if is_leaf {
                max_key_len_items.push(quote! { #field_path_len });

                let on_missing = quote! {
                    <Self as #krate::shadows::KVPersist>::apply_field_default(self, #field_path);
                    result.defaulted += 1;
                };
                load_from_kv_arms.push(kv_codegen::leaf_load(
                    krate,
                    &field_path,
                    quote! { self.#field_name },
                    on_missing,
                ));

                let migrate_from_vec = attrs.migrate_from();
                let migrate_from_keys: Vec<_> = migrate_from_vec.iter().collect();
                let migrate_convert = attrs.migrate_convert();
                load_from_kv_migration_arms.push(kv_codegen::leaf_load_with_migration(
                    krate,
                    &field_path,
                    quote! { self.#field_name },
                    &migrate_from_keys,
                    migrate_convert.as_ref(),
                ));

                persist_to_kv_arms.push(kv_codegen::leaf_persist(
                    krate,
                    &field_path,
                    quote! { self.#field_name },
                ));

                // report_only(persist) fields are NOT in the delta, so skip persist_delta
                if !attrs.is_report_only_persist() {
                    persist_delta_arms.push(kv_codegen::leaf_persist_delta(
                        krate,
                        &field_path,
                        field_name,
                    ));
                }

                is_valid_key_arms.push(kv_codegen::leaf_is_valid_key(&field_path));
                field_count_items.push(kv_codegen::leaf_field_count());
            } else {
                max_key_len_items.push(
                    quote! { #field_path_len + <#field_ty as #krate::shadows::KVPersist>::MAX_KEY_LEN },
                );

                load_from_kv_arms.push(kv_codegen::nested_load(
                    krate,
                    &field_path,
                    field_ty,
                    quote! { &mut self.#field_name },
                ));

                load_from_kv_migration_arms.push(kv_codegen::nested_load_with_migration(
                    krate,
                    &field_path,
                    field_ty,
                    quote! { &mut self.#field_name },
                ));

                persist_to_kv_arms.push(kv_codegen::nested_persist(
                    krate,
                    &field_path,
                    field_ty,
                    quote! { &self.#field_name },
                ));

                // report_only(persist) fields are NOT in the delta, so skip persist_delta
                if !attrs.is_report_only_persist() {
                    persist_delta_arms.push(kv_codegen::nested_persist_delta(
                        krate,
                        &field_path,
                        field_ty,
                        field_name,
                    ));
                }

                is_valid_key_arms.push(kv_codegen::nested_is_valid_key(
                    krate,
                    &field_path,
                    field_ty,
                ));
                is_valid_prefix_arms.push(kv_codegen::nested_is_valid_prefix(
                    krate,
                    &field_path,
                    field_ty,
                ));
                field_count_items.push(kv_codegen::nested_field_count(krate, field_ty));
            }
        }

        // Build const expressions
        // ValueBuf only covers directly-held leaf fields. Nested fields bring their own ValueBuf.
        let max_value_len_expr = build_const_max_expr(max_value_len_items, quote! { 0 });
        let max_key_len_expr = build_const_max_expr(max_key_len_items, quote! { 0 });

        let migration_default = quote! { _ => &[] };
        let default_default = quote! { _ => false };

        // Opaque fields only need MaxSize (for buffer sizing), not full KVPersist
        let kv_where_clause = if opaque_field_types.is_empty() {
            quote! {}
        } else {
            let bounds = opaque_field_types.iter().map(|ty| {
                quote! { #ty: #krate::__macro_support::postcard::experimental::max_size::MaxSize }
            });
            quote! { where #(#bounds),* }
        };

        quote! {
            impl #krate::shadows::KVPersist for #name #kv_where_clause {
                const MAX_KEY_LEN: usize = #max_key_len_expr;
                type ValueBuf = [u8; #max_value_len_expr];
                fn zero_value_buf() -> Self::ValueBuf { [0u8; #max_value_len_expr] }

                fn migration_sources(field_path: &str) -> &'static [#krate::shadows::MigrationSource] {
                    match field_path {
                        #(#migration_arms)*
                        #migration_default
                    }
                }

                fn all_migration_keys() -> impl Iterator<Item = &'static str> {
                    const MIGRATION_KEYS: &[&str] = &[#(#all_migration_from_keys),*];
                    MIGRATION_KEYS.iter().copied()
                }

                fn apply_field_default(&mut self, field_path: &str) -> bool {
                    match field_path {
                        #(#default_arms)*
                        #default_default
                    }
                }

                fn load_from_kv<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &mut self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<#krate::shadows::LoadFieldResult, #krate::shadows::KvError<K::Error>>> {
                    async move {
                        let mut result = #krate::shadows::LoadFieldResult::default();
                        #(#load_from_kv_arms)*
                        Ok(result)
                    }
                }

                fn load_from_kv_with_migration<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &mut self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<#krate::shadows::LoadFieldResult, #krate::shadows::KvError<K::Error>>> {
                    async move {
                        let mut result = #krate::shadows::LoadFieldResult::default();
                        #(#load_from_kv_migration_arms)*
                        Ok(result)
                    }
                }

                fn persist_to_kv<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    &self,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                    kv: &K,
                ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<K::Error>>> {
                    async move {
                        #(#persist_to_kv_arms)*
                        Ok(())
                    }
                }

                fn persist_delta<K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                    delta: &Self::Delta,
                    kv: &K,
                    key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<K::Error>>> {
                    async move {
                        #(#persist_delta_arms)*
                        Ok(())
                    }
                }

                const FIELD_COUNT: usize = 0 #(+ #field_count_items)*;

                fn is_valid_key(rel_key: &str) -> bool {
                    false #(|| #is_valid_key_arms)*
                }

                fn is_valid_prefix(rel_key: &str) -> bool {
                    false #(|| #is_valid_prefix_arms)*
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

    #[cfg(not(feature = "kv_persist"))]
    let persist_report_only_method = quote! {};
    #[cfg(feature = "kv_persist")]
    let persist_report_only_method = {
        let persist_report_only_entry = if persist_report_only_arms.is_empty() {
            quote! {}
        } else {
            quote! {
                fn persist_report_only<__K: #krate::shadows::KVStore>(
                    &self,
                    __prefix: &str,
                    __kv: &__K,
                ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<__K::Error>>> {
                    async move {
                        let mut __key_buf_owned = #krate::__macro_support::heapless::String::<64>::new();
                        let _ = __key_buf_owned.push_str(__prefix);
                        let __key_buf = &mut __key_buf_owned;
                        #(#persist_report_only_arms)*
                        Ok(())
                    }
                }
            }
        };
        quote! {
            #persist_report_only_entry

            fn persist_nested_report_only<__K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                &self,
                __key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                __kv: &__K,
            ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<__K::Error>>> {
                async move {
                    #(#persist_report_only_arms)*
                    Ok(())
                }
            }

            fn persist_reported_kv<__K: #krate::shadows::KVStore, const KEY_LEN: usize>(
                &self,
                __key_buf: &mut #krate::__macro_support::heapless::String<KEY_LEN>,
                __kv: &__K,
            ) -> impl ::core::future::Future<Output = Result<(), #krate::shadows::KvError<__K::Error>>> {
                async move {
                    #(#persist_reported_kv_arms)*
                    Ok(())
                }
            }
        }
    };

    // Generate ReportedFields impl
    let reported_union_fields_impl = quote! {
        impl #krate::shadows::ReportedFields for #reported_name {
            const FIELD_NAMES: &'static [&'static str] = &[#(#field_names),*];

            fn serialize_into_map<S: ::serde::ser::SerializeMap>(
                &self,
                map: &mut S,
            ) -> Result<(), S::Error> {
                #(#reported_serialize_arms)*
                Ok(())
            }

            #persist_report_only_method
        }

        impl #krate::shadows::ReportedDiff for #reported_name {
            fn diff(&mut self, old: &Self) -> bool {
                let mut has_changes = false;
                #(#reported_diff_arms)*
                has_changes
            }
        }
    };

    // Generate builder functions for desired() and reported()
    #[cfg(feature = "builders")]
    let builder_impl = {
        let desired_builder_params: Vec<_> = field_codegens
            .iter()
            .filter_map(|f| f.desired_builder_param.clone())
            .collect();
        let desired_builder_assigns: Vec<_> = field_codegens
            .iter()
            .filter_map(|f| f.desired_builder_assign.clone())
            .collect();
        let reported_builder_params: Vec<_> = field_codegens
            .iter()
            .map(|f| f.reported_builder_param.clone())
            .collect();
        let reported_builder_assigns: Vec<_> = field_codegens
            .iter()
            .map(|f| f.reported_builder_assign.clone())
            .collect();

        quote! {
            #[#krate::__macro_support::bon::bon]
            impl #name {
                #[builder(finish_fn = build)]
                #[allow(clippy::too_many_arguments)]
                #vis fn desired(#(#desired_builder_params)*) -> #delta_name {
                    #delta_name { #(#desired_builder_assigns)* }
                }

                #[builder(finish_fn = build)]
                #[allow(clippy::too_many_arguments)]
                #vis fn reported(#(#reported_builder_params)*) -> #reported_name {
                    #reported_name { #(#reported_builder_assigns)* }
                }
            }
        }
    };

    #[cfg(not(feature = "builders"))]
    let builder_impl = quote! {};

    Ok(CodegenOutput {
        delta_type,
        reported_type,
        shadow_node_impl,
        reported_union_fields_impl,
        builder_impl,
    })
}
