//! ShadowNode implementations for heapless container types.
//!
//! - `heapless::String<N>` — opaque leaf type
//! - `heapless::Vec<T, N>` — opaque leaf type
//! - `heapless::LinearMap<K, V, N>` — map collection with per-entry Patch deltas
//!
//! All implementations are strictly no_std / no_alloc.

use crate::shadows::{
    ParseError, ReportedFields, ShadowNode, VariantResolver, fnv1a_hash, fnv1a_u64,
};
use serde::ser::SerializeMap;

#[cfg(feature = "shadows_kv_persist")]
use crate::shadows::{KVPersist, KVStore, KvError, LoadFieldResult, MapKey, MigrationSource};
#[cfg(feature = "shadows_kv_persist")]
use postcard::experimental::max_size::MaxSize;
#[cfg(feature = "shadows_kv_persist")]
use serde::{Serialize, de::DeserializeOwned};

use crate::shadows::data_types::Patch;

// =============================================================================
// heapless::String<N>
// =============================================================================

impl<const N: usize> ShadowNode for heapless::String<N>
where
    [(); N + 5]:,
{
    type Delta = heapless::String<N>;
    type Reported = heapless::String<N>;

    const SCHEMA_HASH: u64 = fnv1a_hash(b"heapless::String");

    async fn parse_delta<R: VariantResolver>(
        json: &[u8],
        _path: &str,
        _resolver: &R,
    ) -> Result<Self::Delta, ParseError> {
        serde_json_core::from_slice(json)
            .map(|(v, _)| v)
            .map_err(|_| ParseError::Deserialize)
    }

    fn apply_delta(&mut self, delta: &Self::Delta) {
        *self = delta.clone();
    }

    fn into_reported(&self) -> Self::Reported {
        self.clone()
    }

    fn into_delta(&self) -> Self::Delta {
        self.clone()
    }

    fn into_partial_reported(&self, _delta: &Self::Delta) -> Self::Reported {
        self.clone()
    }
}

#[cfg_attr(feature = "shadows_kv_persist", allow(incomplete_features))]
impl<const N: usize> ReportedFields for heapless::String<N>
where
    [(); N + 5]:,
{
    const FIELD_NAMES: &'static [&'static str] = &[];

    fn serialize_into_map<S: SerializeMap>(&self, _map: &mut S) -> Result<(), S::Error> {
        Ok(())
    }

    // `Reported == Self`; reuse the exact-sized State write. The `[(); N + 5]:`
    // bound is the same one the `KVPersist` impl already carries.
    #[cfg(feature = "shadows_kv_persist")]
    fn persist_reported_kv<K: KVStore, const KEY_LEN: usize>(
        &self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> impl core::future::Future<Output = Result<(), KvError<K::Error>>> {
        <Self as KVPersist>::persist_to_kv::<K, KEY_LEN>(self, key_buf, kv)
    }
}

impl<const N: usize> crate::shadows::ReportedDiff for heapless::String<N> {
    fn diff(&mut self, old: &Self) -> bool {
        *self != *old
    }
}

#[cfg(feature = "shadows_kv_persist")]
#[allow(incomplete_features)]
impl<const N: usize> KVPersist for heapless::String<N>
where
    [(); N + 5]:,
{
    const MAX_KEY_LEN: usize = 0;
    type ValueBuf = [u8; N + 5];
    fn zero_value_buf() -> Self::ValueBuf {
        [0u8; N + 5]
    }

    fn migration_sources(_field_path: &str) -> &'static [MigrationSource] {
        &[]
    }

    fn all_migration_keys() -> impl Iterator<Item = &'static str> {
        core::iter::empty()
    }

    fn apply_field_default(&mut self, _field_path: &str) -> bool {
        false
    }

    async fn load_from_kv<K: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<LoadFieldResult, KvError<K::Error>> {
        let mut result = LoadFieldResult::default();
        let mut buf = [0u8; N + 5];
        match kv
            .fetch(key_buf.as_str(), &mut buf)
            .await
            .map_err(KvError::Kv)?
        {
            Some(data) => {
                *self = postcard::from_bytes(data).map_err(|_| KvError::Serialization)?;
                result.loaded += 1;
            }
            None => result.defaulted += 1,
        }
        Ok(result)
    }

    async fn load_from_kv_with_migration<K: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<LoadFieldResult, KvError<K::Error>> {
        self.load_from_kv::<K, KEY_LEN>(key_buf, kv).await
    }

    async fn persist_to_kv<K: KVStore, const KEY_LEN: usize>(
        &self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<(), KvError<K::Error>> {
        let mut buf = [0u8; N + 5];
        let bytes = postcard::to_slice(self, &mut buf).map_err(|_| KvError::Serialization)?;
        kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
    }

    async fn persist_delta<K: KVStore, const KEY_LEN: usize>(
        delta: &Self::Delta,
        kv: &K,
        key_buf: &mut heapless::String<KEY_LEN>,
    ) -> Result<(), KvError<K::Error>> {
        let mut buf = [0u8; N + 5];
        let bytes = postcard::to_slice(delta, &mut buf).map_err(|_| KvError::Serialization)?;
        kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
    }

    const FIELD_COUNT: usize = 1;

    fn is_valid_key(rel_key: &str) -> bool {
        rel_key.is_empty()
    }
}

// =============================================================================
// heapless::Vec<T, N>
// =============================================================================

impl<T, const N: usize> ShadowNode for heapless::Vec<T, N>
where
    T: Clone + Default + serde::Serialize + serde::de::DeserializeOwned,
{
    type Delta = heapless::Vec<T, N>;
    type Reported = heapless::Vec<T, N>;

    const SCHEMA_HASH: u64 = fnv1a_hash(b"heapless::Vec");

    async fn parse_delta<R: VariantResolver>(
        json: &[u8],
        _path: &str,
        _resolver: &R,
    ) -> Result<Self::Delta, ParseError> {
        serde_json_core::from_slice(json)
            .map(|(v, _)| v)
            .map_err(|_| ParseError::Deserialize)
    }

    fn apply_delta(&mut self, delta: &Self::Delta) {
        *self = delta.clone();
    }

    fn into_reported(&self) -> Self::Reported {
        self.clone()
    }

    fn into_delta(&self) -> Self::Delta {
        self.clone()
    }

    fn into_partial_reported(&self, _delta: &Self::Delta) -> Self::Reported {
        self.clone()
    }
}

impl<T, const N: usize> ReportedFields for heapless::Vec<T, N>
where
    T: Clone + Default + serde::Serialize + serde::de::DeserializeOwned,
{
    const FIELD_NAMES: &'static [&'static str] = &[];

    fn serialize_into_map<S: SerializeMap>(&self, _map: &mut S) -> Result<(), S::Error> {
        Ok(())
    }
}

impl<T: PartialEq, const N: usize> crate::shadows::ReportedDiff for heapless::Vec<T, N> {
    fn diff(&mut self, old: &Self) -> bool {
        *self != *old
    }
}

/// `heapless::Vec<T, N>` is stored as an atomic blob value because AWS IoT Shadows
/// treat arrays as normal values — an update to an array replaces the whole array,
/// and it is not possible to update part of an array. This is why `Delta = Self`
/// (full replacement) rather than per-element deltas.
#[cfg(feature = "shadows_kv_persist")]
#[allow(incomplete_features)]
impl<T, const N: usize> KVPersist for heapless::Vec<T, N>
where
    T: Clone + Default + Serialize + DeserializeOwned + MaxSize,
    [(); N * T::POSTCARD_MAX_SIZE + 5]:,
{
    const MAX_KEY_LEN: usize = 0;
    type ValueBuf = [u8; N * T::POSTCARD_MAX_SIZE + 5];
    fn zero_value_buf() -> Self::ValueBuf {
        [0u8; N * T::POSTCARD_MAX_SIZE + 5]
    }

    fn migration_sources(_field_path: &str) -> &'static [MigrationSource] {
        &[]
    }

    fn all_migration_keys() -> impl Iterator<Item = &'static str> {
        core::iter::empty()
    }

    fn apply_field_default(&mut self, _field_path: &str) -> bool {
        false
    }

    async fn load_from_kv<K: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<LoadFieldResult, KvError<K::Error>> {
        let mut result = LoadFieldResult::default();
        let mut buf = [0u8; N * T::POSTCARD_MAX_SIZE + 5];
        match kv
            .fetch(key_buf.as_str(), &mut buf)
            .await
            .map_err(KvError::Kv)?
        {
            Some(data) => {
                *self = postcard::from_bytes(data).map_err(|_| KvError::Serialization)?;
                result.loaded += 1;
            }
            None => result.defaulted += 1,
        }
        Ok(result)
    }

    async fn load_from_kv_with_migration<K: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<LoadFieldResult, KvError<K::Error>> {
        self.load_from_kv::<K, KEY_LEN>(key_buf, kv).await
    }

    async fn persist_to_kv<K: KVStore, const KEY_LEN: usize>(
        &self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K,
    ) -> Result<(), KvError<K::Error>> {
        let mut buf = [0u8; N * T::POSTCARD_MAX_SIZE + 5];
        let bytes = postcard::to_slice(self, &mut buf).map_err(|_| KvError::Serialization)?;
        kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
    }

    async fn persist_delta<K: KVStore, const KEY_LEN: usize>(
        delta: &Self::Delta,
        kv: &K,
        key_buf: &mut heapless::String<KEY_LEN>,
    ) -> Result<(), KvError<K::Error>> {
        let mut buf = [0u8; N * T::POSTCARD_MAX_SIZE + 5];
        let bytes = postcard::to_slice(delta, &mut buf).map_err(|_| KvError::Serialization)?;
        kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
    }

    const FIELD_COUNT: usize = 1;

    fn is_valid_key(rel_key: &str) -> bool {
        rel_key.is_empty()
    }
}

// =============================================================================
// heapless::LinearMap<K, V, N> — Map collection with per-entry Patch deltas
// =============================================================================

/// Delta type for `heapless::LinearMap`-based shadow fields.
///
/// Uses [`Patch`] per entry to support partial map updates:
/// - `Patch::Set(delta)` — update or insert an entry
/// - `Patch::Unset` — remove an entry
///
/// ## Why `Patch::Unset` instead of `null`?
///
/// AWS IoT Shadow does not generate a delta when either `reported` or
/// `desired` is `null`. This means the device never receives a "field was
/// deleted" notification via the normal delta mechanism. `Patch::Unset`
/// is an explicit "remove this entry" marker that can be sent as a desired
/// update and will propagate correctly through the shadow delta flow.
///
/// ## Outer `Option`
///
/// `None` means "no changes to the map" (the map field itself was absent
/// from the delta). `Some(map)` contains per-entry patches.
///
/// Note: This type does not derive `Deserialize` because we use `parse_delta`
/// for JSON parsing to support value types with adjacently-tagged enums
/// (which require alloc for serde Deserialize).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct DeltaLinearMap<K: Eq, D, const N: usize>(
    pub Option<heapless::LinearMap<K, Patch<D>, N>>,
);

/// Reported type for `heapless::LinearMap`-based shadow fields.
///
/// Entries are [`Patch`] so the partial-reported acknowledgment of an
/// `Unset` delta can serialize the removed key as `null` — AWS deletes
/// nulled keys from the reported document, keeping it in sync with the
/// device after an entry removal. `Patch::Set` serializes transparently,
/// so present entries keep the plain `key: value` wire format.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct ReportedLinearMap<K: Eq, R, const N: usize>(pub heapless::LinearMap<K, Patch<R>, N>);

impl<K: Eq, R, const N: usize> From<heapless::LinearMap<K, R, N>> for ReportedLinearMap<K, R, N> {
    fn from(map: heapless::LinearMap<K, R, N>) -> Self {
        let mut reported = heapless::LinearMap::new();
        for (key, value) in map.into_iter() {
            let _ = reported.insert(key, Patch::Set(value));
        }
        Self(reported)
    }
}

impl<K: Eq, D, const N: usize> From<heapless::LinearMap<K, Patch<D>, N>>
    for DeltaLinearMap<K, D, N>
{
    fn from(map: heapless::LinearMap<K, Patch<D>, N>) -> Self {
        Self(Some(map))
    }
}

impl<K: Eq + serde::Serialize + core::fmt::Display, R: ReportedFields, const N: usize>
    ReportedFields for ReportedLinearMap<K, R, N>
{
    const FIELD_NAMES: &'static [&'static str] = &[];

    fn serialize_into_map<S: SerializeMap>(&self, _map: &mut S) -> Result<(), S::Error> {
        Ok(())
    }

    // Entries live under `/{key}`, matching `KVPersist::persist_to_kv`.
    #[cfg(feature = "shadows_kv_persist")]
    async fn persist_nested_report_only<K2: KVStore, const KEY_LEN: usize>(
        &self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K2,
    ) -> Result<(), KvError<K2::Error>> {
        for (key, value) in self.0.iter() {
            if let Patch::Set(value) = value {
                let saved_len = key_buf.len();
                let _ = key_buf.push_str("/");
                let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", key));
                value.persist_nested_report_only(key_buf, kv).await?;
                key_buf.truncate(saved_len);
            }
        }
        Ok(())
    }
}

impl<K: Eq + Clone, R: crate::shadows::ReportedDiff, const N: usize> crate::shadows::ReportedDiff
    for ReportedLinearMap<K, R, N>
{
    fn diff(&mut self, old: &Self) -> bool {
        // Collect keys to remove (unchanged entries). `Unset` entries are
        // always retained — a removal must reach the cloud regardless of
        // what was previously reported for the key.
        let remove_keys: heapless::Vec<K, N> = self
            .0
            .iter_mut()
            .filter_map(|(k, v)| match (v, old.0.get(k)) {
                (Patch::Set(v), Some(Patch::Set(old_v))) => (!v.diff(old_v)).then(|| k.clone()),
                _ => None,
            })
            .collect();

        for k in &remove_keys {
            self.0.remove(k);
        }

        !self.0.is_empty()
    }
}

impl<K, V, const N: usize> ShadowNode for heapless::LinearMap<K, V, N>
where
    K: Clone + Eq + Default + serde::Serialize + serde::de::DeserializeOwned + core::fmt::Display,
    V: ShadowNode + Default,
{
    type Delta = DeltaLinearMap<K, V::Delta, N>;
    type Reported = ReportedLinearMap<K, V::Reported, N>;

    // Values persist decomposed under `/{key}/...`, so a change inside `V`
    // changes the stored layout and must change this hash with it.
    const SCHEMA_HASH: u64 = fnv1a_u64(fnv1a_hash(b"heapless::LinearMap"), V::SCHEMA_HASH);

    async fn parse_delta<R: VariantResolver>(
        json: &[u8],
        path: &str,
        resolver: &R,
    ) -> Result<Self::Delta, ParseError> {
        use crate::shadows::tag_scanner::ObjectScanner;

        // Check for null (no changes)
        if ObjectScanner::is_null_or_empty(json) {
            return Ok(DeltaLinearMap(None));
        }

        let mut scanner = ObjectScanner::new(json).map_err(|_| ParseError::Deserialize)?;
        let mut result: heapless::LinearMap<K, Patch<V::Delta>, N> = heapless::LinearMap::new();

        while let Some((key_bytes, value_bytes)) =
            scanner.next_entry().map_err(|_| ParseError::Deserialize)?
        {
            // Parse the key (key_bytes includes quotes)
            let key: K = serde_json_core::from_slice(key_bytes)
                .map(|(v, _)| v)
                .map_err(|_| ParseError::Deserialize)?;

            // Check for "unset" marker or null
            let trimmed = core::str::from_utf8(value_bytes)
                .map(|s| s.trim())
                .unwrap_or("");
            let patch = if trimmed == "\"unset\"" || trimmed == "null" {
                Patch::Unset
            } else {
                // Build nested path for resolver. Avoid leading `/` when the
                // parent path is empty — the KV store keys don't have leading
                // slashes, so a mismatch breaks variant resolution.
                let mut nested_path = heapless::String::<128>::new();
                let _ = nested_path.push_str(path);
                if !path.is_empty() {
                    let _ = nested_path.push_str("/");
                }
                use core::fmt::Write;
                let _ = write!(nested_path, "{}", &key);

                let delta = V::parse_delta(value_bytes, &nested_path, resolver).await?;
                Patch::Set(delta)
            };

            let _ = result.insert(key, patch);
        }

        Ok(DeltaLinearMap(Some(result)))
    }

    fn apply_delta(&mut self, delta: &Self::Delta) {
        if let Some(ref patches) = delta.0 {
            for (key, patch) in patches.iter() {
                match patch {
                    Patch::Set(d) => {
                        if let Some(existing) = self.get_mut(key) {
                            existing.apply_delta(d);
                        } else {
                            let mut new_val = V::default();
                            new_val.apply_delta(d);
                            let _ = self.insert(key.clone(), new_val);
                        }
                    }
                    Patch::Unset => {
                        self.remove(key);
                    }
                }
            }
        }
    }

    fn into_reported(&self) -> Self::Reported {
        let mut reported = heapless::LinearMap::new();
        for (key, value) in self.iter() {
            let _ = reported.insert(key.clone(), Patch::Set(value.into_reported()));
        }
        ReportedLinearMap(reported)
    }

    fn into_delta(&self) -> Self::Delta {
        let mut map = heapless::LinearMap::new();
        for (key, value) in self.iter() {
            let _ = map.insert(key.clone(), Patch::Set(value.into_delta()));
        }
        DeltaLinearMap(Some(map))
    }

    fn into_partial_reported(&self, delta: &Self::Delta) -> Self::Reported {
        let mut reported = heapless::LinearMap::new();
        if let Some(ref patches) = delta.0 {
            for (key, patch) in patches.iter() {
                match patch {
                    Patch::Set(inner_delta) => {
                        if let Some(v) = self.get(key) {
                            let _ = reported.insert(
                                key.clone(),
                                Patch::Set(v.into_partial_reported(inner_delta)),
                            );
                        } else {
                            // New key not yet in state — use default with delta
                            // applied, mirroring the apply_delta pattern.
                            let mut new_val = V::default();
                            new_val.apply_delta(inner_delta);
                            let _ = reported.insert(
                                key.clone(),
                                Patch::Set(new_val.into_partial_reported(inner_delta)),
                            );
                        }
                    }
                    Patch::Unset => {
                        // Acknowledge the removal as `null` so AWS deletes the
                        // key from the reported document. Without this the
                        // stale entry lingers, and re-adding an identical
                        // entry later produces no delta (desired == stale
                        // reported), so the device would never see the re-add.
                        let _ = reported.insert(key.clone(), Patch::Unset);
                    }
                }
            }
        }
        ReportedLinearMap(reported)
    }

    fn desired_cleanup(&self, delta: &Self::Delta) -> Option<Self::Delta> {
        if let Some(ref patches) = delta.0 {
            let mut result: heapless::LinearMap<K, Patch<V::Delta>, N> = heapless::LinearMap::new();
            let mut has_cleanup = false;

            for (key, patch) in patches.iter() {
                match patch {
                    Patch::Set(inner_delta) => {
                        if let Some(v) = self.get(key)
                            && let Some(inner_cleanup) = v.desired_cleanup(inner_delta)
                        {
                            let _ = result.insert(key.clone(), Patch::Set(inner_cleanup));
                            has_cleanup = true;
                        }
                    }
                    Patch::Unset => {
                        // Null the `"unset"` tombstone in desired alongside the
                        // reported-side null: otherwise desired keeps a value
                        // for a key reported no longer has, leaving a pending
                        // delta that re-fires on every shadow change.
                        let _ = result.insert(key.clone(), Patch::Unset);
                        has_cleanup = true;
                    }
                }
            }

            if has_cleanup {
                Some(DeltaLinearMap(Some(result)))
            } else {
                None
            }
        } else {
            None
        }
    }
}

/// LinearMap uses individual key storage to avoid large manifest buffers.
///
/// Storage format:
/// - `prefix/__n__`     → postcard u16 (entry count)
/// - `prefix/__k/0`     → postcard K (key at index 0)
/// - `prefix/__k/1`     → postcard K (key at index 1)
/// - `prefix/{key}/...` → value data (delegated to V)
///
/// This eliminates the `[(); N*(K::MAX_KEY_DISPLAY_LEN+5)+5]:` where bound
/// that previously propagated to user crates. Only `K: MapKey` (which brings
/// `K::KeyBuf`) and `V: KVPersist` are needed.
#[cfg(feature = "shadows_kv_persist")]
impl<K, V, const N: usize> KVPersist for heapless::LinearMap<K, V, N>
where
    K: MapKey + Default + Serialize + DeserializeOwned,
    V: KVPersist + Default,
{
    // "/{key}" + sub-key length
    const MAX_KEY_LEN: usize = 1 + K::MAX_KEY_DISPLAY_LEN + V::MAX_KEY_LEN;

    // Only direct serialization is the u16 count (3 bytes max for postcard varint)
    type ValueBuf = [u8; 3];
    fn zero_value_buf() -> Self::ValueBuf {
        [0u8; 3]
    }

    fn migration_sources(_field_path: &str) -> &'static [MigrationSource] {
        &[]
    }

    fn all_migration_keys() -> impl Iterator<Item = &'static str> {
        core::iter::empty()
    }

    fn apply_field_default(&mut self, _field_path: &str) -> bool {
        false
    }

    async fn load_from_kv<K2: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K2,
    ) -> Result<LoadFieldResult, KvError<K2::Error>> {
        let mut result = LoadFieldResult::default();

        // Read entry count
        let __saved_len = key_buf.len();
        let _ = key_buf.push_str("/__n__");
        let mut count_buf = [0u8; 3];
        let count: u16 = match kv
            .fetch(key_buf.as_str(), &mut count_buf)
            .await
            .map_err(KvError::Kv)?
        {
            Some(data) => postcard::from_bytes(data).map_err(|_| KvError::Serialization)?,
            None => {
                key_buf.truncate(__saved_len);
                result.defaulted += 1;
                return Ok(result);
            }
        };
        key_buf.truncate(__saved_len);

        // Read each key from individual slots
        for i in 0..count {
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/__k/");
            let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", i));

            let mut kb = K::zero_key_buf();
            let key: K = match kv
                .fetch(key_buf.as_str(), kb.as_mut())
                .await
                .map_err(KvError::Kv)?
            {
                Some(data) => postcard::from_bytes(data).map_err(|_| KvError::Serialization)?,
                None => {
                    key_buf.truncate(__saved_len);
                    continue; // Skip missing key slots
                }
            };
            key_buf.truncate(__saved_len);

            // Build entry prefix: key_buf + "/" + display(key)
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/");
            let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", &key));

            let mut value = V::default();
            let inner = value.load_from_kv::<K2, KEY_LEN>(key_buf, kv).await?;
            result.merge(inner);
            key_buf.truncate(__saved_len);

            let _ = self.insert(key, value);
        }

        Ok(result)
    }

    async fn load_from_kv_with_migration<K2: KVStore, const KEY_LEN: usize>(
        &mut self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K2,
    ) -> Result<LoadFieldResult, KvError<K2::Error>> {
        self.load_from_kv::<K2, KEY_LEN>(key_buf, kv).await
    }

    async fn persist_to_kv<K2: KVStore, const KEY_LEN: usize>(
        &self,
        key_buf: &mut heapless::String<KEY_LEN>,
        kv: &K2,
    ) -> Result<(), KvError<K2::Error>> {
        let mut index: u16 = 0;

        for (key, value) in self.iter() {
            // Write key to slot
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/__k/");
            let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", index));

            let mut kb = K::zero_key_buf();
            let bytes = postcard::to_slice(key, kb.as_mut()).map_err(|_| KvError::Serialization)?;
            kv.store(key_buf.as_str(), bytes)
                .await
                .map_err(KvError::Kv)?;
            key_buf.truncate(__saved_len);

            // Write value
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/");
            let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", key));
            value.persist_to_kv::<K2, KEY_LEN>(key_buf, kv).await?;
            key_buf.truncate(__saved_len);

            index += 1;
        }

        // Write count
        let __saved_len = key_buf.len();
        let _ = key_buf.push_str("/__n__");
        let mut count_buf = [0u8; 3];
        let bytes =
            postcard::to_slice(&index, &mut count_buf).map_err(|_| KvError::Serialization)?;
        kv.store(key_buf.as_str(), bytes)
            .await
            .map_err(KvError::Kv)?;
        key_buf.truncate(__saved_len);

        Ok(())
    }

    async fn persist_delta<K2: KVStore, const KEY_LEN: usize>(
        delta: &Self::Delta,
        kv: &K2,
        key_buf: &mut heapless::String<KEY_LEN>,
    ) -> Result<(), KvError<K2::Error>> {
        if let Some(ref patches) = delta.0 {
            // Read current keys from individual slots
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/__n__");
            let mut count_buf = [0u8; 3];
            let current_count: u16 = match kv
                .fetch(key_buf.as_str(), &mut count_buf)
                .await
                .map_err(KvError::Kv)?
            {
                Some(data) => postcard::from_bytes(data).unwrap_or(0),
                None => 0,
            };
            key_buf.truncate(__saved_len);

            let mut current_keys: heapless::Vec<K, N> = heapless::Vec::new();
            for i in 0..current_count {
                let __saved_len = key_buf.len();
                let _ = key_buf.push_str("/__k/");
                let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", i));

                let mut kb = K::zero_key_buf();
                if let Some(data) = kv
                    .fetch(key_buf.as_str(), kb.as_mut())
                    .await
                    .map_err(KvError::Kv)?
                    && let Ok(key) = postcard::from_bytes::<K>(data)
                {
                    let _ = current_keys.push(key);
                }
                key_buf.truncate(__saved_len);
            }

            // Apply patches
            for (key, patch) in patches.iter() {
                match patch {
                    Patch::Set(d) => {
                        let __saved_len = key_buf.len();
                        let _ = key_buf.push_str("/");
                        let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", key));
                        V::persist_delta::<K2, KEY_LEN>(d, kv, key_buf).await?;
                        key_buf.truncate(__saved_len);

                        // Add to keys if not present
                        if !current_keys.iter().any(|k| k == key) {
                            let _ = current_keys.push(key.clone());
                        }
                    }
                    Patch::Unset => {
                        // Remove entry and any sub-keys
                        let __saved_len = key_buf.len();
                        let _ = key_buf.push_str("/");
                        let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", key));
                        kv.remove(key_buf.as_str()).await.map_err(KvError::Kv)?;

                        let _ = key_buf.push_str("/");
                        let _ = kv
                            .remove_if(key_buf.as_str(), |_| true)
                            .await
                            .map_err(KvError::Kv)?;
                        key_buf.truncate(__saved_len);

                        // Remove from keys
                        current_keys.retain(|k| k != key);
                    }
                }
            }

            // Rewrite all key slots + count
            // First, remove old slots that may be beyond new count
            for i in current_keys.len()..current_count as usize {
                let __saved_len = key_buf.len();
                let _ = key_buf.push_str("/__k/");
                let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", i));
                let _ = kv.remove(key_buf.as_str()).await;
                key_buf.truncate(__saved_len);
            }

            // Write new key slots
            for (i, key) in current_keys.iter().enumerate() {
                let __saved_len = key_buf.len();
                let _ = key_buf.push_str("/__k/");
                let _ = core::fmt::Write::write_fmt(key_buf, format_args!("{}", i));

                let mut kb = K::zero_key_buf();
                let bytes =
                    postcard::to_slice(key, kb.as_mut()).map_err(|_| KvError::Serialization)?;
                kv.store(key_buf.as_str(), bytes)
                    .await
                    .map_err(KvError::Kv)?;
                key_buf.truncate(__saved_len);
            }

            // Write updated count
            let __saved_len = key_buf.len();
            let _ = key_buf.push_str("/__n__");
            let new_count = current_keys.len() as u16;
            let mut count_buf = [0u8; 3];
            let bytes = postcard::to_slice(&new_count, &mut count_buf)
                .map_err(|_| KvError::Serialization)?;
            kv.store(key_buf.as_str(), bytes)
                .await
                .map_err(KvError::Kv)?;
            key_buf.truncate(__saved_len);
        }

        Ok(())
    }

    const FIELD_COUNT: usize = 1; // the __n__ key; map entries are dynamic

    fn is_valid_key(rel_key: &str) -> bool {
        rel_key == "/__n__"
    }

    fn is_valid_prefix(rel_key: &str) -> bool {
        // Key slots: /__k/...
        // Entry data: /...
        rel_key.starts_with("/__k/") || rel_key.starts_with("/")
    }
}

// =============================================================================
// [T; N] — Fixed-size arrays as atomic blob values
// =============================================================================

/// Fixed-size arrays are treated as atomic blob values because AWS IoT Shadows
/// treat arrays as normal values — an update to an array replaces the whole array,
/// and it is not possible to update part of an array. This is why `Delta = Self`
/// (full replacement) rather than per-element deltas.
///
/// Supported for sizes 1..=16 (serde only provides Serialize/Deserialize impls
/// for arrays up to size 32 via concrete impls, not generic const N).
macro_rules! impl_array_shadow_node {
    ($($n:literal),+) => { $(
        impl<T> ShadowNode for [T; $n]
        where
            T: Clone + Default + serde::Serialize + serde::de::DeserializeOwned,
        {
            type Delta = [T; $n];
            type Reported = [T; $n];

            const SCHEMA_HASH: u64 = fnv1a_hash(b"[T; N]");

            async fn parse_delta<R: VariantResolver>(
                json: &[u8],
                _path: &str,
                _resolver: &R,
            ) -> Result<Self::Delta, ParseError> {
                serde_json_core::from_slice(json)
                    .map(|(v, _)| v)
                    .map_err(|_| ParseError::Deserialize)
            }

            fn apply_delta(&mut self, delta: &Self::Delta) {
                *self = delta.clone();
            }

            fn into_reported(&self) -> Self::Reported {
                self.clone()
            }

            fn into_delta(&self) -> Self::Delta {
                self.clone()
            }

            fn into_partial_reported(&self, _delta: &Self::Delta) -> Self::Reported {
                self.clone()
            }
        }

        impl<T> ReportedFields for [T; $n]
        where
            T: Clone + Default + serde::Serialize + serde::de::DeserializeOwned,
        {
            const FIELD_NAMES: &'static [&'static str] = &[];

            fn serialize_into_map<S: SerializeMap>(&self, _map: &mut S) -> Result<(), S::Error> {
                Ok(())
            }
        }
    )+ };
}

impl_array_shadow_node!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);

#[cfg(feature = "shadows_kv_persist")]
macro_rules! impl_array_kv_persist {
    ($($n:literal),+) => { $(
        #[allow(incomplete_features)]
        impl<T> KVPersist for [T; $n]
        where
            T: Clone + Default + Serialize + DeserializeOwned + MaxSize,
            [(); $n * T::POSTCARD_MAX_SIZE]:,
        {
            const MAX_KEY_LEN: usize = 0;
            type ValueBuf = [u8; $n * T::POSTCARD_MAX_SIZE];
            fn zero_value_buf() -> Self::ValueBuf { [0u8; $n * T::POSTCARD_MAX_SIZE] }

            fn migration_sources(_field_path: &str) -> &'static [MigrationSource] {
                &[]
            }

            fn all_migration_keys() -> impl Iterator<Item = &'static str> {
                core::iter::empty()
            }

            fn apply_field_default(&mut self, _field_path: &str) -> bool {
                false
            }

            async fn load_from_kv<K: KVStore, const KEY_LEN: usize>(
                &mut self,
                key_buf: &mut heapless::String<KEY_LEN>,
                kv: &K,
            ) -> Result<LoadFieldResult, KvError<K::Error>> {
                let mut result = LoadFieldResult::default();
                let mut buf = [0u8; $n * T::POSTCARD_MAX_SIZE];
                match kv.fetch(key_buf.as_str(), buf.as_mut()).await.map_err(KvError::Kv)? {
                    Some(data) => {
                        *self = postcard::from_bytes(data).map_err(|_| KvError::Serialization)?;
                        result.loaded += 1;
                    }
                    None => result.defaulted += 1,
                }
                Ok(result)
            }

            async fn load_from_kv_with_migration<K: KVStore, const KEY_LEN: usize>(
                &mut self,
                key_buf: &mut heapless::String<KEY_LEN>,
                kv: &K,
            ) -> Result<LoadFieldResult, KvError<K::Error>> {
                self.load_from_kv::<K, KEY_LEN>(key_buf, kv).await
            }

            async fn persist_to_kv<K: KVStore, const KEY_LEN: usize>(
                &self,
                key_buf: &mut heapless::String<KEY_LEN>,
                kv: &K,
            ) -> Result<(), KvError<K::Error>> {
                let mut buf = [0u8; $n * T::POSTCARD_MAX_SIZE];
                let bytes = postcard::to_slice(self, buf.as_mut()).map_err(|_| KvError::Serialization)?;
                kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
            }

            async fn persist_delta<K: KVStore, const KEY_LEN: usize>(
                delta: &Self::Delta,
                kv: &K,
                key_buf: &mut heapless::String<KEY_LEN>,
            ) -> Result<(), KvError<K::Error>> {
                let mut buf = [0u8; $n * T::POSTCARD_MAX_SIZE];
                let bytes = postcard::to_slice(delta, buf.as_mut()).map_err(|_| KvError::Serialization)?;
                kv.store(key_buf.as_str(), bytes).await.map_err(KvError::Kv)
            }

            const FIELD_COUNT: usize = 1;

            fn is_valid_key(rel_key: &str) -> bool {
                rel_key.is_empty()
            }
        }
    )+ };
}

#[cfg(feature = "shadows_kv_persist")]
impl_array_kv_persist!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the map hash used to be a constant, so a change to the
    /// value type never changed the root shadow's hash and `load()` never took
    /// the migration path for decomposed map values.
    #[test]
    fn linear_map_schema_hash_covers_value_type() {
        assert_ne!(
            <heapless::LinearMap<heapless::String<4>, u32, 4> as ShadowNode>::SCHEMA_HASH,
            <heapless::LinearMap<heapless::String<4>, bool, 4> as ShadowNode>::SCHEMA_HASH
        );
    }

    #[test]
    fn test_linear_map_apply_delta_set() {
        let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> = heapless::LinearMap::new();

        let mut patches = heapless::LinearMap::new();
        let _ = patches.insert(heapless::String::try_from("a").unwrap(), Patch::Set(42u32));
        let delta = DeltaLinearMap(Some(patches));

        map.apply_delta(&delta);
        assert_eq!(
            map.get(&heapless::String::<4>::try_from("a").unwrap()),
            Some(&42)
        );
    }

    #[test]
    fn test_linear_map_apply_delta_unset() {
        let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> = heapless::LinearMap::new();
        let _ = map.insert(heapless::String::try_from("a").unwrap(), 42);

        let mut patches = heapless::LinearMap::new();
        let _ = patches.insert(
            heapless::String::try_from("a").unwrap(),
            Patch::<u32>::Unset,
        );
        let delta = DeltaLinearMap(Some(patches));

        map.apply_delta(&delta);
        assert!(
            map.get(&heapless::String::<4>::try_from("a").unwrap())
                .is_none()
        );
    }

    #[test]
    fn test_linear_map_unset_acks_null_in_reported_and_desired() {
        let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> = heapless::LinearMap::new();
        let _ = map.insert(heapless::String::try_from("p1").unwrap(), 100);

        let mut patches = heapless::LinearMap::new();
        let _ = patches.insert(
            heapless::String::try_from("p1").unwrap(),
            Patch::<u32>::Unset,
        );
        let delta = DeltaLinearMap(Some(patches));
        map.apply_delta(&delta);

        // Reported ack must null the removed key so AWS deletes it — leaving
        // it out would keep the stale entry, and a later re-add of an
        // identical entry would produce no delta.
        let reported = map.into_partial_reported(&delta);
        let json = serde_json_core::to_string::<_, 64>(&reported).unwrap();
        assert_eq!(json.as_str(), r#"{"p1":null}"#);

        // Desired cleanup must null the "unset" tombstone, or it lingers as a
        // permanent pending delta.
        let cleanup = map
            .desired_cleanup(&delta)
            .expect("unset must produce desired cleanup");
        let json = serde_json_core::to_string::<_, 64>(&cleanup).unwrap();
        assert_eq!(json.as_str(), r#"{"p1":null}"#);
    }

    #[test]
    fn test_reported_linear_map_diff_retains_unset() {
        use crate::shadows::ReportedDiff;

        let key = heapless::String::<4>::try_from("p1").unwrap();

        let mut old: ReportedLinearMap<heapless::String<4>, u32, 4> = ReportedLinearMap::default();
        let _ = old.0.insert(key.clone(), Patch::Set(100));

        // Unset entries survive diff even when the old report had the key
        let mut new: ReportedLinearMap<heapless::String<4>, u32, 4> = ReportedLinearMap::default();
        let _ = new.0.insert(key.clone(), Patch::Unset);
        assert!(new.diff(&old));
        assert!(matches!(new.0.get(&key), Some(Patch::Unset)));

        // Unchanged Set entries are still pruned
        let mut unchanged: ReportedLinearMap<heapless::String<4>, u32, 4> =
            ReportedLinearMap::default();
        let _ = unchanged.0.insert(key.clone(), Patch::Set(100));
        assert!(!unchanged.diff(&old));
    }

    #[test]
    fn test_linear_map_apply_delta_none() {
        let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> = heapless::LinearMap::new();
        let _ = map.insert(heapless::String::try_from("a").unwrap(), 42);

        let delta = DeltaLinearMap::<heapless::String<4>, u32, 4>(None);
        map.apply_delta(&delta);
        assert_eq!(
            map.get(&heapless::String::<4>::try_from("a").unwrap()),
            Some(&42)
        );
    }

    #[cfg(all(test, feature = "shadows_kv_persist", feature = "std"))]
    mod kv_tests {
        use super::*;

        #[tokio::test]
        async fn test_linear_map_kv_roundtrip() {
            use crate::shadows::store::FileKVStore;

            let kv = FileKVStore::temp().unwrap();
            kv.init().await.unwrap();

            let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> =
                heapless::LinearMap::new();
            let _ = map.insert(heapless::String::try_from("x").unwrap(), 10);
            let _ = map.insert(heapless::String::try_from("y").unwrap(), 20);

            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("test");
            map.persist_to_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            let mut loaded: heapless::LinearMap<heapless::String<4>, u32, 4> =
                heapless::LinearMap::new();
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("test");
            let result = loaded
                .load_from_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            assert_eq!(result.loaded, 2);
            assert_eq!(
                loaded.get(&heapless::String::<4>::try_from("x").unwrap()),
                Some(&10)
            );
            assert_eq!(
                loaded.get(&heapless::String::<4>::try_from("y").unwrap()),
                Some(&20)
            );
        }

        #[tokio::test]
        async fn test_linear_map_persist_delta() {
            use crate::shadows::store::FileKVStore;

            let kv = FileKVStore::temp().unwrap();
            kv.init().await.unwrap();

            let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> =
                heapless::LinearMap::new();
            let _ = map.insert(heapless::String::try_from("a").unwrap(), 1);
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("test");
            map.persist_to_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            let mut patches = heapless::LinearMap::new();
            let _ = patches.insert(heapless::String::try_from("b").unwrap(), Patch::Set(2u32));
            let _ = patches.insert(
                heapless::String::try_from("a").unwrap(),
                Patch::<u32>::Unset,
            );
            let delta = DeltaLinearMap(Some(patches));

            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("test");
            <heapless::LinearMap<heapless::String<4>, u32, 4> as KVPersist>::persist_delta::<
                FileKVStore,
                128,
            >(&delta, &kv, &mut key_buf)
            .await
            .unwrap();

            let mut loaded: heapless::LinearMap<heapless::String<4>, u32, 4> =
                heapless::LinearMap::new();
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("test");
            loaded
                .load_from_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            assert!(
                loaded
                    .get(&heapless::String::<4>::try_from("a").unwrap())
                    .is_none()
            );
            assert_eq!(
                loaded.get(&heapless::String::<4>::try_from("b").unwrap()),
                Some(&2)
            );
        }
    }

    #[cfg(all(test, feature = "shadows_kv_persist", feature = "std"))]
    mod array_kv_tests {
        use super::*;
        use crate::shadows::store::FileKVStore;

        #[tokio::test]
        async fn test_array_kv_roundtrip() {
            let kv = FileKVStore::temp().unwrap();
            kv.init().await.unwrap();

            let arr: [u32; 4] = [10, 20, 30, 40];
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("arr");
            arr.persist_to_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            let mut loaded = [0u32; 4];
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("arr");
            let result = loaded
                .load_from_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            assert_eq!(result.loaded, 1);
            assert_eq!(loaded, [10, 20, 30, 40]);
        }

        #[tokio::test]
        async fn test_array_persist_delta() {
            let kv = FileKVStore::temp().unwrap();
            kv.init().await.unwrap();

            let arr: [u32; 3] = [1, 2, 3];
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("arr");
            arr.persist_to_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            // Delta replaces entire array
            let new_arr: [u32; 3] = [4, 5, 6];
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("arr");
            <[u32; 3] as KVPersist>::persist_delta::<FileKVStore, 128>(&new_arr, &kv, &mut key_buf)
                .await
                .unwrap();

            let mut loaded = [0u32; 3];
            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("arr");
            loaded
                .load_from_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            assert_eq!(loaded, [4, 5, 6]);
        }
    }

    #[cfg(all(test, feature = "shadows_kv_persist", feature = "std"))]
    mod linear_map_format_tests {
        use super::*;
        use crate::shadows::store::FileKVStore;

        #[tokio::test]
        async fn test_linear_map_individual_key_format() {
            let kv = FileKVStore::temp().unwrap();
            kv.init().await.unwrap();

            let mut map: heapless::LinearMap<heapless::String<4>, u32, 4> =
                heapless::LinearMap::new();
            let _ = map.insert(heapless::String::try_from("a").unwrap(), 10);
            let _ = map.insert(heapless::String::try_from("b").unwrap(), 20);

            let mut key_buf = heapless::String::<128>::new();
            let _ = key_buf.push_str("m");
            map.persist_to_kv::<FileKVStore, 128>(&mut key_buf, &kv)
                .await
                .unwrap();

            // Verify __n__ key exists with count = 2
            let mut buf = [0u8; 3];
            let data = kv.fetch("m/__n__", &mut buf).await.unwrap().unwrap();
            let count: u16 = postcard::from_bytes(data).unwrap();
            assert_eq!(count, 2);

            // Verify individual key slots exist
            let mut key_buf = [0u8; 10];
            let data = kv.fetch("m/__k/0", &mut key_buf).await.unwrap().unwrap();
            let _key0: heapless::String<4> = postcard::from_bytes(data).unwrap();
            let data = kv.fetch("m/__k/1", &mut key_buf).await.unwrap().unwrap();
            let _key1: heapless::String<4> = postcard::from_bytes(data).unwrap();
        }

        #[tokio::test]
        async fn test_linear_map_is_valid_key() {
            type Map = heapless::LinearMap<heapless::String<4>, u32, 4>;
            assert!(<Map as KVPersist>::is_valid_key("/__n__"));
            assert!(!<Map as KVPersist>::is_valid_key("/something"));
            assert!(<Map as KVPersist>::is_valid_prefix("/__k/0"));
            assert!(<Map as KVPersist>::is_valid_prefix("/x"));
        }
    }
}
