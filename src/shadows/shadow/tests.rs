//! Tests for Shadow KV persistence

use super::Shadow;
use crate::mqtt::mock::MockMqttClient;
use crate::shadows::store::{FileKVStore, InMemory, KVStore};
use crate::shadows::{DeltaContent, DeltaMode};

// =========================================================================
// Phase 8 Tests - Test fixtures using proc macros
// =========================================================================
//
// The derive macros now use `proc-macro-crate` to automatically detect whether
// they're used inside the rustot crate (generating `crate::` paths) or externally
// (generating `::rustot::` paths).

use crate::shadows::ShadowNode;
use postcard::experimental::max_size::MaxSize;
use rustot_derive::shadow_root;
use serde::{Deserialize, Serialize};

// Test fixture: SimpleConfig (shadow name = "device")
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct SimpleConfig {
    value: u32,
}

// Test fixture: NetworkShadow (shadow name = "network")
#[shadow_root(name = "network")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct NetworkShadow {
    value: u32,
}

// =========================================================================
// Phase 5 Migration Test Fixtures
// =========================================================================

use rustot_derive::shadow_node;

// Config with migration from old key
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct MigratedConfig {
    #[shadow_attr(migrate(from = "/old_timeout"))]
    timeout: u32,
}

// Old config (for rollback tests) - simulates old firmware
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct OldConfig {
    old_timeout: u32,
}

// Current config (for orphan tests)
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct CurrentConfig {
    timeout: u32,
}

// =========================================================================
// Phase 6 Enum Test Fixtures
// =========================================================================

// For serde rename test
#[shadow_node]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct WpaConfig {
    psk_length: u8,
}

#[shadow_node]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
enum WifiAuth {
    #[serde(rename = "none")]
    #[default]
    Open,
    Wpa2(WpaConfig),
}

#[shadow_root(name = "wifi")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct AuthConfig {
    auth: WifiAuth,
}

// =========================================================================
// Phase 7 Delta Apply/Save Test Fixtures
// =========================================================================

#[shadow_root(name = "test")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct TestConfig {
    timeout: u32,
    enabled: bool,
    retries: u8,
}

#[shadow_node]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct InnerConfig {
    timeout: u32,
    retries: u8,
}

#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct DeviceShadow {
    config: InnerConfig,
    version: u32,
}

// =========================================================================
// Phase 8 Type Conversion Migration Test Fixtures
// =========================================================================

use crate::shadows::MigrationError;

// Conversion: u8 -> u16
fn u8_to_u16(old: &[u8], new: &mut [u8]) -> Result<usize, MigrationError> {
    let val: u8 = postcard::from_bytes(old).map_err(|_| MigrationError::InvalidSourceFormat)?;
    let serialized =
        postcard::to_slice(&(val as u16), new).map_err(|_| MigrationError::ConversionFailed)?;
    Ok(serialized.len())
}

// Conversion: ms (u32) -> secs (u32)
fn ms_to_secs(old: &[u8], new: &mut [u8]) -> Result<usize, MigrationError> {
    let ms: u32 = postcard::from_bytes(old).map_err(|_| MigrationError::InvalidSourceFormat)?;
    let secs = ms / 1000;
    let serialized =
        postcard::to_slice(&secs, new).map_err(|_| MigrationError::ConversionFailed)?;
    Ok(serialized.len())
}

// Conversion that always fails
fn failing_convert(_: &[u8], _: &mut [u8]) -> Result<usize, MigrationError> {
    Err(MigrationError::ConversionFailed)
}

// Fixture: Type conversion u8 -> u16
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct TypeMigratedConfig {
    #[shadow_attr(migrate(from = "/precision", convert = u8_to_u16))]
    precision: u16,
}

// Fixture: ms to secs conversion
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct MsToSecsConfig {
    #[shadow_attr(migrate(from = "/timeout_ms", convert = ms_to_secs))]
    timeout_secs: u32,
}

// Fixture: Failing conversion
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct FailingConversionConfig {
    #[shadow_attr(migrate(from = "/old_value", convert = failing_convert))]
    value: u16,
}

// Fixture: Multiple migration sources
#[shadow_root(name = "device")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
struct MultiSourceConfig {
    #[shadow_attr(migrate(from = "/old_value"), migrate(from = "/legacy_value"))]
    current_value: u32,
}

// Helper functions for tests - will be used when Phase 8 tests are enabled
#[allow(dead_code)]
fn encode<T: serde::Serialize>(val: T) -> Vec<u8> {
    let mut buf = [0u8; 256];
    let slice = postcard::to_slice(&val, &mut buf).unwrap();
    slice.to_vec()
}

#[allow(dead_code)]
async fn setup_kv(entries: &[(&str, &[u8])]) -> FileKVStore {
    let kv = FileKVStore::temp().unwrap();
    for (key, value) in entries {
        kv.store(key, value).await.unwrap();
    }
    kv
}

#[allow(dead_code)]
fn empty_kv() -> FileKVStore {
    FileKVStore::temp().unwrap()
}

#[allow(dead_code)]
async fn kv_has_key(kv: &FileKVStore, key: &str) -> bool {
    let mut buf = [0u8; 256];
    kv.fetch(key, &mut buf).await.unwrap().is_some()
}

#[allow(dead_code)]
async fn kv_fetch_decode<T: serde::de::DeserializeOwned>(kv: &FileKVStore, key: &str) -> T {
    let mut buf = [0u8; 256];
    let data = kv.fetch(key, &mut buf).await.unwrap().unwrap();
    postcard::from_bytes(data).unwrap()
}

// =========================================================================
// Schema Hash Change Detection Tests
// =========================================================================

#[tokio::test]
async fn test_load_detects_schema_change() {
    // Store a different schema hash (simulates old firmware)
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/value", &encode(42u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    // Shadow borrows KVStore via & reference (interior mutability)
    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    assert!(!result.first_boot); // Not first boot - hash existed
    assert!(result.schema_changed); // But hash didn't match
}

#[tokio::test]
async fn test_load_no_schema_change_when_hash_matches() {
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &SimpleConfig::SCHEMA_HASH.to_le_bytes(),
        ),
        ("device/value", &encode(42u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    assert!(!result.first_boot);
    assert!(!result.schema_changed);
    assert_eq!(shadow.state().await.unwrap().value, 42);
}

#[tokio::test]
async fn test_first_boot_initializes_and_persists() {
    // Empty store = first boot
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    assert!(result.first_boot); // First boot detected
    assert!(!result.schema_changed); // Not a schema change - it's first boot

    // Verify hash was written
    let hash_key = "device/__schema_hash__";
    assert!(kv_has_key(&kv, hash_key).await);

    // Verify fields were persisted with defaults
    let value: u32 = kv_fetch_decode(&kv, "device/value").await;
    assert_eq!(value, SimpleConfig::default().value);
}

#[tokio::test]
async fn test_first_boot_then_normal_boot() {
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    // First boot
    {
        let shadow1 = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
        let result1 = shadow1.load().await.unwrap();
        assert!(result1.first_boot);
    }

    // Second boot - should be normal load
    {
        let shadow2 = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
        let result2 = shadow2.load().await.unwrap();
        assert!(!result2.first_boot);
        assert!(!result2.schema_changed);
    }
}

// =========================================================================
// Multiple Shadows Sharing Same KVStore Tests
// =========================================================================

#[tokio::test]
async fn test_multiple_shadows_share_kvstore() {
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    // Multiple shadows can share the same KVStore via & references
    // This is the key benefit of interior mutability
    let device = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let network = Shadow::<NetworkShadow, _, _>::new(&kv, &mqtt);

    // Both initialize on first boot (different prefixes, same KVStore)
    device.load().await.unwrap();
    network.load().await.unwrap();

    // Modify via apply_and_save (Phase 7)
    let delta = DeltaSimpleConfig { value: Some(42) };
    device.apply_and_save(&delta).await.unwrap();

    let delta = DeltaNetworkShadow { value: Some(99) };
    network.apply_and_save(&delta).await.unwrap();

    // Reload fresh - still sharing the same KVStore
    let device2 = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let network2 = Shadow::<NetworkShadow, _, _>::new(&kv, &mqtt);

    device2.load().await.unwrap();
    network2.load().await.unwrap();

    assert_eq!(device2.state().await.unwrap().value, 42);
    assert_eq!(network2.state().await.unwrap().value, 99);
}

// =========================================================================
// Non-Persisted Shadow (InMemory) Tests
// =========================================================================

#[tokio::test]
async fn test_in_memory_shadow_initializes_defaults() {
    // Non-persisted shadow using InMemory KVStore
    let kv = InMemory::<SimpleConfig>::new();
    let mqtt = MockMqttClient::new("test-client");
    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    // First boot since InMemory starts with defaults
    assert!(result.first_boot);
    assert_eq!(shadow.state().await.unwrap(), SimpleConfig::default());
}

#[tokio::test]
async fn test_in_memory_shadow_apply_and_save_updates_state() {
    let kv = InMemory::<SimpleConfig>::new();
    let mqtt = MockMqttClient::new("test-client");
    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    let delta = DeltaSimpleConfig { value: Some(42) };
    shadow.apply_and_save(&delta).await.unwrap();

    // State updated in InMemory
    assert_eq!(shadow.state().await.unwrap().value, 42);
}

#[tokio::test]
async fn test_in_memory_shadow_persists_across_shadow_instances() {
    // InMemory now persists state within the same KVStore instance
    let kv = InMemory::<SimpleConfig>::new();
    let mqtt = MockMqttClient::new("test-client");

    {
        let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
        shadow.load().await.unwrap();

        let delta = DeltaSimpleConfig { value: Some(42) };
        shadow.apply_and_save(&delta).await.unwrap();
    }

    // Create new shadow pointing to same KVStore - state persists
    let shadow2 = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    shadow2.load().await.unwrap();

    assert_eq!(shadow2.state().await.unwrap().value, 42);
}

#[tokio::test]
async fn test_new_in_memory_kvstore_has_default_state() {
    // New InMemory KVStore starts with default state
    let kv = InMemory::<SimpleConfig>::new();
    let mqtt = MockMqttClient::new("test-client");
    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert_eq!(
        shadow.state().await.unwrap().value,
        SimpleConfig::default().value
    );
}

// =========================================================================
// Phase 5 Tests: Migration Logic
// =========================================================================

// =========================================================================
// 5.1 Migration Source Resolution
// =========================================================================

#[tokio::test]
async fn test_migration_prefers_primary_key_over_old() {
    // Both old and new keys exist - must use new key
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &MigratedConfig::SCHEMA_HASH.to_le_bytes(),
        ),
        ("device/timeout", &encode(5000u32)),
        ("device/old_timeout", &encode(9999u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MigratedConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert_eq!(shadow.state().await.unwrap().timeout, 5000); // NOT 9999
}

#[tokio::test]
async fn test_migration_multiple_sources_tried_in_order() {
    // Only second source exists (old_value doesn't exist, legacy_value does)
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/legacy_value", &encode(42u32)),
        // "old_value" doesn't exist
        // "current_value" doesn't exist
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MultiSourceConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert_eq!(shadow.state().await.unwrap().current_value, 42);
}

#[tokio::test]
async fn test_migration_type_conversion_when_new_type_fails_deserialize() {
    // Key exists at migration source with old type (u8), field expects new type (u16)
    // Conversion function converts u8 -> u16
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/precision", &encode(42u8)), // old type at migration source
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<TypeMigratedConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert_eq!(shadow.state().await.unwrap().precision, 42u16); // converted
}

// =========================================================================
// 5.2 OTA-Safe Two-Phase Behavior
// =========================================================================

#[tokio::test]
async fn test_load_writes_new_key_but_preserves_old() {
    // Set up with old schema hash to trigger migration
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/old_timeout", &encode(5000u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MigratedConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    assert_eq!(result.fields_migrated, 1);

    // New key written
    assert!(kv_has_key(&kv, "device/timeout").await);
    // Old key STILL exists (for rollback)
    assert!(kv_has_key(&kv, "device/old_timeout").await);
}

#[tokio::test]
async fn test_commit_removes_old_keys_only_after_explicit_call() {
    // Set up with old schema hash to trigger migration
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/old_timeout", &encode(5000u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MigratedConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Old key still there
    assert!(kv_has_key(&kv, "device/old_timeout").await);

    // Now commit (after boot marked successful)
    shadow.commit().await.unwrap();

    // Old key gone
    assert!(!kv_has_key(&kv, "device/old_timeout").await);
    // New key still there
    assert!(kv_has_key(&kv, "device/timeout").await);
}

#[tokio::test]
async fn test_rollback_scenario_old_firmware_reads_old_keys() {
    // Simulate: new firmware migrated, then rollback to old firmware
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &OldConfig::SCHEMA_HASH.to_le_bytes(),
        ),
        ("device/timeout", &encode(5000u32)), // new key (from migration)
        ("device/old_timeout", &encode(5000u32)), // old key (preserved)
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    // "Old firmware" only knows about old_timeout
    let old_shadow = Shadow::<OldConfig, _, _>::new(&kv, &mqtt);
    old_shadow.load().await.unwrap();

    assert_eq!(old_shadow.state().await.unwrap().old_timeout, 5000); // Works!
}

// =========================================================================
// 5.3 Type Conversion Edge Cases
// =========================================================================

#[tokio::test]
async fn test_conversion_function_receives_correct_bytes() {
    // Verify the conversion wrapper correctly deserializes old type,
    // calls user function, and serializes new type
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/timeout_ms", &encode(5000u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MsToSecsConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert_eq!(shadow.state().await.unwrap().timeout_secs, 5); // 5000ms -> 5s
}

#[tokio::test]
async fn test_conversion_failure_propagates_error() {
    // Conversion function always fails - error should propagate
    let kv = setup_kv(&[
        ("device/__schema_hash__", &0xDEADBEEFu64.to_le_bytes()),
        ("device/old_value", &encode(123u32)), // Value at migration source (not primary key)
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<FailingConversionConfig, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await;

    assert!(result.is_err());
}

// =========================================================================
// 5.4 Commit Orphan Detection
// =========================================================================

#[tokio::test]
async fn test_commit_removes_truly_orphaned_keys() {
    // Simulate: old schema had "device/removed_field", new schema doesn't
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &0xDEADBEEFu64.to_le_bytes(), // Different hash to trigger migration
        ),
        ("device/timeout", &encode(5000u32)), // current field
        ("device/removed_field", &encode(123u32)), // orphaned - not in schema
        ("device/also_removed", &encode(456u32)), // orphaned - not in schema
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<CurrentConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();
    shadow.commit().await.unwrap();

    // Current field preserved
    assert!(kv_has_key(&kv, "device/timeout").await);
    // Orphaned keys removed
    assert!(!kv_has_key(&kv, "device/removed_field").await);
    assert!(!kv_has_key(&kv, "device/also_removed").await);
}

#[tokio::test]
async fn test_commit_preserves_inactive_enum_variant_fields() {
    // Inactive variant fields are NOT orphans - they should be preserved during commit
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Dhcp"),
        (
            "wifi/ip/Static/address",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 100]).unwrap()),
        ),
        (
            "wifi/ip/Static/gateway",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 1]).unwrap()),
        ),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Verify state is Dhcp
    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));

    // Commit should NOT remove the Static variant fields
    shadow.commit().await.unwrap();

    // Static fields should still exist (they're valid keys, not orphans)
    assert!(kv_has_key(&kv, "wifi/ip/Static/address").await);
    assert!(kv_has_key(&kv, "wifi/ip/Static/gateway").await);
}

#[tokio::test]
async fn test_commit_does_not_affect_other_shadow_prefixes() {
    // GC for "device" should not touch "network" keys
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &0xDEADBEEFu64.to_le_bytes(), // Different hash to trigger migration
        ),
        ("device/timeout", &encode(5000u32)),
        ("network/some_key", &encode(123u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<CurrentConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();
    shadow.commit().await.unwrap();

    // Network keys untouched
    assert!(kv_has_key(&kv, "network/some_key").await);
}

// =========================================================================
// Phase 6 Tests: Enum Handling
// =========================================================================

// Phase 6 test fixtures - using different names to avoid conflict with earlier tests

#[shadow_node]
#[derive(Clone, Default, Serialize, Deserialize)]
struct StaticIpCfg {
    #[shadow_attr(opaque)]
    address: heapless::Vec<u8, 4>,
    #[shadow_attr(opaque)]
    gateway: heapless::Vec<u8, 4>,
}

// Test struct using explicit max_size (doesn't require MaxSize trait on field type)
#[allow(dead_code)]
#[shadow_node]
#[derive(Clone, Default, Serialize, Deserialize)]
struct ExplicitSizeCfg {
    // Using opaque with explicit max_size - heapless::Vec still implements MaxSize,
    // but the explicit size takes precedence and no MaxSize bound is required
    #[shadow_attr(opaque(max_size = 32))]
    data: heapless::Vec<u8, 8>,
}

#[shadow_node]
#[derive(Clone, Default, Serialize, Deserialize)]
enum IpSettingsCfg {
    #[default]
    Dhcp,
    Static(StaticIpCfg),
}

// Test: report_only fields with borrowed types work because they're not persisted to KV.
// &'static str doesn't implement MaxSize, but report_only fields skip KV codegen entirely.
#[allow(dead_code)]
#[shadow_node]
#[derive(Clone, Default, Serialize)]
struct ReportOnlyStaticTest {
    normal_field: u32,
    #[shadow_attr(report_only, opaque)]
    status: &'static str,
}

// Regression (compile-guard): `report_only(persist)` must honor an explicit
// `opaque(max_size = N)` and NOT require the field type to implement `MaxSize`.
// `PersistedBlob` deliberately does not derive `MaxSize`; before the fix the
// generated `persist_report_only` arm referenced `<PersistedBlob as MaxSize>`
// and this failed to compile.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
struct PersistedBlob {
    value: heapless::String<16>,
}

#[allow(dead_code)]
#[shadow_root(name = "persist_opaque")]
#[derive(Clone, Default, Serialize, Deserialize)]
struct ReportOnlyPersistOpaqueTest {
    normal: u32,
    #[shadow_attr(report_only(persist), opaque(max_size = 64))]
    blob: PersistedBlob,
}

// Round-trip for a nested adjacently-tagged `report_only(persist)` enum, plus the
// partial-report merge (below).
#[shadow_node]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct ActiveParams {
    #[shadow_attr(opaque(max_size = 32))]
    label: String,
    counter: u32,
}

#[shadow_node]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "params", rename_all = "snake_case")]
enum NodeMode {
    #[default]
    Idle,
    Active(ActiveParams),
}

#[shadow_root(name = "node_persist")]
#[derive(Clone, Default, Serialize, Deserialize)]
struct NodeShadow {
    threshold: String,
    #[shadow_attr(report_only(persist))]
    mode: NodeMode,
}

#[tokio::test]
async fn test_report_only_persist_nested_enum_roundtrips_and_merges() {
    use crate::shadows::{KVPersist, ReportedFields, ShadowNode};

    let kv = FileKVStore::temp().unwrap();
    let prefix = "node_persist";

    async fn load(kv: &FileKVStore, prefix: &str) -> NodeMode {
        let mut state = NodeShadow::default();
        let mut kb = heapless::String::<64>::new();
        kb.push_str(prefix).unwrap();
        state.load_from_kv(&mut kb, kv).await.unwrap();
        state.mode
    }

    // 1. Full report of the data variant → decomposed persist → load round-trips.
    let full = ReportedNodeShadow {
        mode: Some(
            NodeMode::Active(ActiveParams {
                label: "alpha".into(),
                counter: 2,
            })
            .into_reported(),
        ),
        ..Default::default()
    };
    full.persist_report_only(prefix, &kv).await.unwrap();

    match load(&kv, prefix).await {
        NodeMode::Active(p) => {
            assert_eq!(p.label, "alpha");
            assert_eq!(p.counter, 2);
        }
        other => panic!("expected Active, got {other:?}"),
    }

    // 2. Partial report (counter only) must PRESERVE label — the merge happens at
    //    load because the unreported (`None`) key keeps its prior value.
    let partial = ReportedNodeShadow {
        mode: Some(ReportedNodeMode::Active(ReportedActiveParams {
            label: None,
            counter: Some(3),
        })),
        ..Default::default()
    };
    partial.persist_report_only(prefix, &kv).await.unwrap();

    match load(&kv, prefix).await {
        NodeMode::Active(p) => {
            assert_eq!(
                p.label, "alpha",
                "partial report must not clobber unreported field"
            );
            assert_eq!(p.counter, 3);
        }
        other => panic!("expected Active, got {other:?}"),
    }

    // 3. Variant switch to a unit variant — tag-driven load ignores the now-stale
    //    `active/*` keys still in KV.
    let idle = ReportedNodeShadow {
        mode: Some(ReportedNodeMode::Idle),
        ..Default::default()
    };
    idle.persist_report_only(prefix, &kv).await.unwrap();
    assert_eq!(load(&kv, prefix).await, NodeMode::Idle);
}

// A `report_only(persist)` field nested in a map entry must be saved too, not
// only ones on the root.
#[shadow_node]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct NetEntry {
    name: heapless::String<8>,
    #[shadow_attr(report_only(persist))]
    verified: bool,
}

#[shadow_root(name = "nested_persist")]
#[derive(Clone, Default, Serialize, Deserialize)]
struct NestedPersistShadow {
    nets: heapless::LinearMap<u8, NetEntry, 2>,
}

#[tokio::test]
async fn test_report_only_persist_nested_in_map_entry() {
    use crate::shadows::impls::ReportedLinearMap;
    use crate::shadows::{KVPersist, Patch, ReportedFields};

    let kv = FileKVStore::temp().unwrap();
    let prefix = "nested_persist";

    let mut state = NestedPersistShadow::default();
    state
        .nets
        .insert(
            0,
            NetEntry {
                name: "lab".try_into().unwrap(),
                verified: false,
            },
        )
        .unwrap();
    let mut kb = heapless::String::<64>::new();
    kb.push_str(prefix).unwrap();
    state.persist_to_kv(&mut kb, &kv).await.unwrap();

    let mut nets = heapless::LinearMap::new();
    let _ = nets.insert(
        0u8,
        Patch::Set(ReportedNetEntry {
            name: None,
            verified: Some(true),
        }),
    );
    let reported = ReportedNestedPersistShadow {
        nets: Some(ReportedLinearMap(nets)),
    };
    reported.persist_report_only(prefix, &kv).await.unwrap();

    let mut loaded = NestedPersistShadow::default();
    let mut kb = heapless::String::<64>::new();
    kb.push_str(prefix).unwrap();
    loaded.load_from_kv(&mut kb, &kv).await.unwrap();
    let entry = loaded.nets.get(&0).unwrap();
    assert!(entry.verified, "nested report_only(persist) was not saved");
    assert_eq!(entry.name, "lab");
}

#[shadow_root(name = "wifi")]
#[derive(Clone, Default, Serialize, Deserialize)]
struct WifiCfg {
    ip: IpSettingsCfg,
}

// Helper to fetch raw bytes from KV (not postcard-decoded)
#[allow(dead_code)]
async fn kv_fetch_raw(kv: &FileKVStore, key: &str) -> Vec<u8> {
    let mut buf = [0u8; 256];
    kv.fetch(key, &mut buf).await.unwrap().unwrap().to_vec()
}

// =========================================================================
// 6.1 Enum Load Sequence
// =========================================================================

#[tokio::test]
async fn test_enum_load_sets_variant_before_reading_fields() {
    // If variant isn't set first, field deserialization fails with Absent
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Static"), // plain UTF-8, not postcard
        (
            "wifi/ip/Static/address",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 100]).unwrap()),
        ),
        (
            "wifi/ip/Static/gateway",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 1]).unwrap()),
        ),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    let state = shadow.state().await.unwrap();
    match &state.ip {
        IpSettingsCfg::Static(cfg) => {
            assert_eq!(cfg.address.as_slice(), &[192, 168, 1, 100]);
        }
        IpSettingsCfg::Dhcp => panic!("Wrong variant loaded"),
    }
}

#[tokio::test]
async fn test_enum_load_missing_variant_uses_default() {
    // No _variant key -> use #[default] variant
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap(); // First boot - initializes defaults

    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));
}

#[tokio::test]
async fn test_enum_load_ignores_inactive_variant_fields() {
    // _variant says Dhcp, but Static fields exist in KV (orphans from previous)
    // Should not error, just ignore them
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Dhcp"),
        (
            "wifi/ip/Static/address",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 100]).unwrap()),
        ), // orphan
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap(); // Should not fail

    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));
}

// =========================================================================
// 6.2 Enum Persistence via First-Boot and apply_and_save
// =========================================================================

#[tokio::test]
async fn test_enum_first_boot_writes_variant_key_as_utf8() {
    // First boot (empty KV) persists defaults including _variant keys
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    let result = shadow.load().await.unwrap();

    assert!(result.first_boot);

    // Default variant (Dhcp) stored as plain UTF-8, not postcard
    let variant = kv_fetch_raw(&kv, "wifi/ip/_variant").await;
    assert_eq!(variant, b"Dhcp");
}

#[tokio::test]
async fn test_enum_apply_and_save_writes_variant_key_as_utf8() {
    // Use apply_and_save to change variant and verify UTF-8 storage
    let kv = empty_kv();
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap(); // First boot - sets Dhcp

    // Apply delta to change to Static variant
    let delta = DeltaWifiCfg {
        ip: Some(DeltaIpSettingsCfg::Static(DeltaStaticIpCfg {
            address: Some(heapless::Vec::from_slice(&[10, 0, 0, 1]).unwrap()),
            gateway: Some(heapless::Vec::from_slice(&[10, 0, 0, 254]).unwrap()),
        })),
    };
    shadow.apply_and_save(&delta).await.unwrap();

    // Verify variant key is plain UTF-8, not postcard
    let variant = kv_fetch_raw(&kv, "wifi/ip/_variant").await;
    assert_eq!(variant, b"Static");
}

#[tokio::test]
async fn test_enum_variant_switch_preserves_inactive_fields() {
    // Was Static, apply_and_save to Dhcp - Static fields should be PRESERVED
    // (they are valid keys, not orphans)
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Static"),
        (
            "wifi/ip/Static/address",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 100]).unwrap()),
        ),
        (
            "wifi/ip/Static/gateway",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 1]).unwrap()),
        ),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Verify we loaded Static variant
    match &shadow.state().await.unwrap().ip {
        IpSettingsCfg::Static(cfg) => {
            assert_eq!(cfg.address.as_slice(), &[192, 168, 1, 100]);
        }
        _ => panic!("Expected Static variant"),
    }

    // Switch to Dhcp
    let delta = DeltaWifiCfg {
        ip: Some(DeltaIpSettingsCfg::Dhcp),
    };
    shadow.apply_and_save(&delta).await.unwrap();

    // Verify state is now Dhcp
    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));

    // Static fields should still be in KV (preserved for future switch back)
    assert!(kv_has_key(&kv, "wifi/ip/Static/address").await);
    assert!(kv_has_key(&kv, "wifi/ip/Static/gateway").await);
}

#[tokio::test]
async fn test_enum_variant_switch_and_back_restores_values_on_reload() {
    // Design decision: Switching variants at runtime uses defaults from delta,
    // but preserved KV values are restored on RELOAD (e.g., after reboot).
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Static"),
        (
            "wifi/ip/Static/address",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 100]).unwrap()),
        ),
        (
            "wifi/ip/Static/gateway",
            &encode(heapless::Vec::<u8, 4>::from_slice(&[192, 168, 1, 1]).unwrap()),
        ),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Switch to Dhcp
    let delta = DeltaWifiCfg {
        ip: Some(DeltaIpSettingsCfg::Dhcp),
    };
    shadow.apply_and_save(&delta).await.unwrap();
    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));

    // Switch back to Static (without providing address/gateway in delta)
    let delta = DeltaWifiCfg {
        ip: Some(DeltaIpSettingsCfg::Static(DeltaStaticIpCfg {
            address: None, // Not providing new values
            gateway: None,
        })),
    };
    shadow.apply_and_save(&delta).await.unwrap();

    // At runtime, we get defaults (since delta didn't provide values)
    // But on reload, we should get the preserved KV values

    // Simulate reboot by creating new shadow instance
    let shadow2 = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow2.load().await.unwrap();

    // After reload, original values should be restored from KV
    match &shadow2.state().await.unwrap().ip {
        IpSettingsCfg::Static(cfg) => {
            assert_eq!(cfg.address.as_slice(), &[192, 168, 1, 100]);
            assert_eq!(cfg.gateway.as_slice(), &[192, 168, 1, 1]);
        }
        _ => panic!("Expected Static variant after reload"),
    }
}

// =========================================================================
// 6.3 Serde Rename Interaction
// =========================================================================

#[tokio::test]
async fn test_enum_serde_rename_affects_variant_key() {
    // #[serde(rename = "none")] on Open variant
    let kv = setup_kv(&[
        (
            "wifi/__schema_hash__",
            &AuthConfig::SCHEMA_HASH.to_le_bytes(),
        ),
        ("wifi/auth/_variant", b"none"), // serde-renamed
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<AuthConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    assert!(matches!(shadow.state().await.unwrap().auth, WifiAuth::Open));
}

// =========================================================================
// 6.4 parse_delta accepts both bare-string and object forms
// =========================================================================
//
// Serde emits externally-tagged unit variants as `"bar"` and newtype
// variants as `{"baz": {...}}`. parse_delta has to accept both so
// round-tripping its own output through the shadow does not break.

#[shadow_node]
#[derive(Clone, Default, Serialize, Deserialize)]
struct BazInner {
    qux: u32,
}

#[shadow_node]
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Foo {
    #[default]
    Bar,
    Baz(BazInner),
}

#[tokio::test]
async fn test_externally_tagged_parse_delta_bare_string_unit_variant() {
    use crate::shadows::NullResolver;

    let delta = Foo::parse_delta(br#""bar""#, "", &NullResolver)
        .await
        .unwrap();
    let mut state = Foo::Baz(BazInner::default());
    state.apply_delta(&delta);
    assert!(matches!(state, Foo::Bar));
}

#[tokio::test]
async fn test_externally_tagged_parse_delta_bare_string_with_whitespace() {
    use crate::shadows::NullResolver;

    let delta = Foo::parse_delta(b"  \n\"bar\"\t ", "", &NullResolver)
        .await
        .unwrap();
    let mut state = Foo::Baz(BazInner::default());
    state.apply_delta(&delta);
    assert!(matches!(state, Foo::Bar));
}

#[tokio::test]
async fn test_externally_tagged_parse_delta_object_newtype_variant() {
    use crate::shadows::NullResolver;

    let delta = Foo::parse_delta(br#"{"baz": {"qux": 42}}"#, "", &NullResolver)
        .await
        .unwrap();
    let mut state = Foo::Bar;
    state.apply_delta(&delta);
    match state {
        Foo::Baz(inner) => assert_eq!(inner.qux, 42),
        _ => panic!("expected Baz"),
    }
}

#[tokio::test]
async fn test_externally_tagged_parse_delta_unknown_bare_string_errors() {
    use crate::shadows::{NullResolver, ParseError};

    let result = Foo::parse_delta(br#""qux""#, "", &NullResolver).await;
    assert!(matches!(result, Err(ParseError::UnknownVariant)));
}

// =========================================================================
// Phase 7 Tests: Delta Apply and Save
// =========================================================================

#[tokio::test]
async fn test_apply_and_save_only_persists_some_fields() {
    // Set up KV with initial values
    let kv = setup_kv(&[
        (
            "test/__schema_hash__",
            &TestConfig::SCHEMA_HASH.to_le_bytes(),
        ),
        ("test/timeout", &encode(1000u32)),
        ("test/enabled", &encode(false)),
        ("test/retries", &encode(3u8)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<TestConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Delta only changes timeout
    let delta = DeltaTestConfig {
        timeout: Some(5000),
        enabled: None,
        retries: None,
    };
    shadow.apply_and_save(&delta).await.unwrap();
    // delta still available if needed

    // State updated
    assert_eq!(shadow.state().await.unwrap().timeout, 5000);

    // Only timeout written to KV (check write count or value)
    // enabled and retries should have original values
    let timeout: u32 = kv_fetch_decode(&kv, "test/timeout").await;
    let enabled: bool = kv_fetch_decode(&kv, "test/enabled").await;

    assert_eq!(timeout, 5000);
    assert!(!enabled); // unchanged
}

#[tokio::test]
async fn test_apply_and_save_enum_variant_change() {
    // Delta changes enum variant from Dhcp to Static
    let kv = setup_kv(&[
        ("wifi/__schema_hash__", &WifiCfg::SCHEMA_HASH.to_le_bytes()),
        ("wifi/ip/_variant", b"Dhcp"),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<WifiCfg, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();
    assert!(matches!(
        shadow.state().await.unwrap().ip,
        IpSettingsCfg::Dhcp
    ));

    // Apply delta that changes to Static variant with values
    let delta = DeltaWifiCfg {
        ip: Some(DeltaIpSettingsCfg::Static(DeltaStaticIpCfg {
            address: Some(heapless::Vec::from_slice(&[10, 0, 0, 50]).unwrap()),
            gateway: Some(heapless::Vec::from_slice(&[10, 0, 0, 1]).unwrap()),
        })),
    };
    shadow.apply_and_save(&delta).await.unwrap();

    // Verify state changed
    match &shadow.state().await.unwrap().ip {
        IpSettingsCfg::Static(cfg) => {
            assert_eq!(cfg.address.as_slice(), &[10, 0, 0, 50]);
            assert_eq!(cfg.gateway.as_slice(), &[10, 0, 0, 1]);
        }
        _ => panic!("Expected Static variant"),
    }

    // Verify KV was updated
    let variant = kv_fetch_raw(&kv, "wifi/ip/_variant").await;
    assert_eq!(variant, b"Static");

    let addr: heapless::Vec<u8, 4> = kv_fetch_decode(&kv, "wifi/ip/Static/address").await;
    assert_eq!(addr.as_slice(), &[10, 0, 0, 50]);
}

#[tokio::test]
async fn test_apply_and_save_nested_struct_fields() {
    let kv = setup_kv(&[
        (
            "device/__schema_hash__",
            &DeviceShadow::SCHEMA_HASH.to_le_bytes(),
        ),
        ("device/config/timeout", &encode(1000u32)),
        ("device/config/retries", &encode(3u8)),
        ("device/version", &encode(1u32)),
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<DeviceShadow, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Delta changes only nested timeout
    let delta = DeltaDeviceShadow {
        config: Some(DeltaInnerConfig {
            timeout: Some(9999),
            retries: None,
        }),
        version: None,
    };
    shadow.apply_and_save(&delta).await.unwrap();

    // Only timeout updated
    let timeout: u32 = kv_fetch_decode(&kv, "device/config/timeout").await;
    let retries: u8 = kv_fetch_decode(&kv, "device/config/retries").await;

    assert_eq!(timeout, 9999);
    assert_eq!(retries, 3); // unchanged
}

// =========================================================================
// Phase 8 Tests: Adjacently-Tagged Enum Support
// =========================================================================

mod adjacently_tagged {
    use super::*;
    use crate::shadows::store::StateStore;
    use rustot_derive::shadow_node;

    // Inner config type for Sio variant
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct SioConfig {
        #[serde(rename = "polarity")]
        pub polarity: bool,
    }

    // Inner config type for IoLink variant
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct IoLinkConfig {
        pub cycle_time: u16,
    }

    // Adjacently-tagged enum
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    #[serde(tag = "mode", content = "config", rename_all = "lowercase")]
    pub enum PortMode {
        #[default]
        Inactive,
        Sio(SioConfig),
        IoLink(IoLinkConfig),
    }

    #[shadow_node]
    #[shadow_attr(default_unknown_variant)]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    #[serde(tag = "mode", content = "config", rename_all = "lowercase")]
    pub enum LenientPortMode {
        #[default]
        Inactive,
        Sio(SioConfig),
    }

    #[tokio::test]
    async fn test_unknown_variant_fails_parse_by_default() {
        use crate::shadows::{ParseError, ShadowNode};

        let store = InMemory::<PortMode>::new();
        store.set_state("/test", &PortMode::Inactive).await.unwrap();
        let resolver = store.resolver("/test");

        let result = PortMode::parse_delta(br#"{"mode": "future_mode"}"#, "", &resolver).await;
        assert!(matches!(result, Err(ParseError::UnknownVariant)));

        let delta = PortMode::parse_delta(br#"{"mode": "sio"}"#, "", &resolver)
            .await
            .unwrap();
        assert_eq!(delta.mode, DeltaMode::Known(PortModeVariant::Sio));
    }

    #[test]
    fn test_adjacently_tagged_delta_is_struct() {
        // Verify DeltaPortMode is a struct with mode and config fields
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Sio),
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };

        // Test Default
        let default_delta = DeltaPortMode::default();
        assert!(default_delta.mode.is_absent());
        assert!(matches!(default_delta.config, DeltaContent::Absent));

        // Test mode-only
        let mode_only = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Inactive),
            config: DeltaContent::Absent,
        };
        assert_eq!(mode_only.mode, DeltaMode::Known(PortModeVariant::Inactive));

        // Test config-only
        let config_only = DeltaPortMode {
            mode: DeltaMode::Absent,
            config: DeltaContent::Value(DeltaPortModeConfig::IoLink(DeltaIoLinkConfig {
                cycle_time: Some(1000),
            })),
        };
        assert!(config_only.mode.is_absent());

        // Verify that the delta has both mode and config
        assert_eq!(delta.mode, DeltaMode::Known(PortModeVariant::Sio));
    }

    #[test]
    fn test_adjacently_tagged_variant_enum_generated() {
        // Verify PortModeVariant enum exists and has correct variants
        let inactive = PortModeVariant::Inactive;
        let sio = PortModeVariant::Sio;
        let iolink = PortModeVariant::IoLink;

        // Test equality
        assert_eq!(inactive, PortModeVariant::Inactive);
        assert_ne!(inactive, sio);
        assert_ne!(sio, iolink);

        // Test Default (should be Inactive)
        let default_variant = PortModeVariant::default();
        assert_eq!(default_variant, PortModeVariant::Inactive);

        // Test Clone and Copy
        let cloned = inactive.clone();
        assert_eq!(cloned, inactive);

        let copied: PortModeVariant = inactive;
        assert_eq!(copied, inactive);
    }

    #[tokio::test]
    async fn test_adjacently_tagged_delta_serialization() {
        // Test JSON serialization of delta with mode and config
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Sio),
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };

        let json = serde_json::to_string(&delta).unwrap();
        // Adjacently-tagged: config holds the inner data directly, not wrapped in {"sio": ...}
        assert_eq!(json, r#"{"mode":"sio","config":{"polarity":true}}"#);

        // Test deserialization using parse_delta
        use crate::shadows::{NullResolver, ShadowNode};
        let parsed = PortMode::parse_delta(json.as_bytes(), "", &NullResolver)
            .await
            .unwrap();
        assert_eq!(parsed.mode, DeltaMode::Known(PortModeVariant::Sio));
    }

    #[tokio::test]
    async fn test_adjacently_tagged_mode_only_delta() {
        // Test mode-only delta (no config)
        let json = br#"{"mode": "inactive"}"#;
        use crate::shadows::{NullResolver, ShadowNode};
        let delta = PortMode::parse_delta(json, "", &NullResolver)
            .await
            .unwrap();
        assert_eq!(delta.mode, DeltaMode::Known(PortModeVariant::Inactive));
        assert!(matches!(delta.config, DeltaContent::Absent));
    }

    #[tokio::test]
    async fn test_adjacently_tagged_config_only_delta() {
        // Test config-only delta (partial update) with fallback mode from existing state
        // For adjacently-tagged enums, the content field contains the raw config,
        // not wrapped in a variant tag. The variant is determined by the mode field
        // (or fallback from resolver).

        // Set up InMemory store with current state set to Sio variant
        let store = InMemory::<PortMode>::new();
        store
            .set_state("/test", &PortMode::Sio(SioConfig { polarity: true }))
            .await
            .unwrap();
        let resolver = store.resolver("/test");

        let json = br#"{"config": {"polarity": false}}"#;
        let delta = PortMode::parse_delta(json, "", &resolver).await.unwrap();
        assert!(delta.mode.has_value()); // fallback from resolver
        assert!(matches!(delta.config, DeltaContent::Value(_)));

        if let DeltaContent::Value(DeltaPortModeConfig::Sio(sio_config)) = delta.config {
            assert_eq!(sio_config.polarity, Some(false));
        } else {
            panic!("Expected Sio config");
        }
    }

    #[test]
    fn test_adjacently_tagged_reported_type() {
        // Test that Reported type is an enum
        let _inactive = ReportedPortMode::Inactive;
        let sio = ReportedPortMode::Sio(ReportedSioConfig {
            polarity: Some(false),
        });

        // Verify Default works (should be Inactive)
        let default_reported = ReportedPortMode::default();
        match default_reported {
            ReportedPortMode::Inactive => {}
            _ => panic!("Expected Inactive as default"),
        }

        // Verify Clone works
        let cloned_sio = sio.clone();
        match cloned_sio {
            ReportedPortMode::Sio(config) => {
                assert_eq!(config.polarity, Some(false));
            }
            _ => panic!("Expected Sio variant"),
        }
    }

    #[test]
    fn test_adjacently_tagged_reported_serialization() {
        // Test adjacently-tagged serialization with nested config
        let reported = ReportedPortMode::Sio(ReportedSioConfig {
            polarity: Some(true),
        });

        let json = serde_json::to_string(&reported).unwrap();

        // Should serialize as adjacently-tagged: {"mode": "sio", "config": {...}}
        assert!(json.contains("\"mode\""));
        assert!(json.contains("\"sio\""));
        assert!(json.contains("\"config\""), "config key should be present");
        assert!(json.contains("\"polarity\""));

        // Test Inactive variant - should have mode and config with null fields
        let inactive = ReportedPortMode::Inactive;
        let json_inactive = serde_json::to_string(&inactive).unwrap();
        assert!(json_inactive.contains("\"mode\""));
        assert!(json_inactive.contains("\"inactive\""));
        assert!(json_inactive.contains("\"config\""));
    }

    #[test]
    fn test_adjacently_tagged_apply_mode_only() {
        use crate::shadows::ShadowNode;
        // Test applying a mode-only delta
        let mut port_mode = PortMode::Inactive;

        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Sio),
            config: DeltaContent::Absent,
        };

        port_mode.apply_delta(&delta);

        // Variant should change to Sio with default config
        match port_mode {
            PortMode::Sio(config) => {
                assert_eq!(config.polarity, false); // Default
            }
            _ => panic!("Expected Sio variant"),
        }
    }

    #[test]
    fn test_adjacently_tagged_apply_config_only_matching_variant() {
        use crate::shadows::ShadowNode;
        // Test applying config-only delta when variant matches
        let mut port_mode = PortMode::Sio(SioConfig { polarity: false });

        let delta = DeltaPortMode {
            mode: DeltaMode::Absent,
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };

        port_mode.apply_delta(&delta);

        // Config should update
        match port_mode {
            PortMode::Sio(config) => {
                assert_eq!(config.polarity, true);
            }
            _ => panic!("Expected Sio variant"),
        }
    }

    #[test]
    fn test_adjacently_tagged_apply_config_only_wrong_variant() {
        use crate::shadows::ShadowNode;
        // Test applying config-only delta when variant doesn't match
        let mut port_mode = PortMode::Inactive;

        let delta = DeltaPortMode {
            mode: DeltaMode::Absent,
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };

        port_mode.apply_delta(&delta);

        // With new design, mismatched config is ignored (no error)
        // Variant should remain Inactive
        assert!(matches!(port_mode, PortMode::Inactive));
    }

    #[test]
    fn test_adjacently_tagged_apply_mode_and_config() {
        use crate::shadows::ShadowNode;
        // Test applying both mode and config in one delta
        let mut port_mode = PortMode::Inactive;

        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::IoLink),
            config: DeltaContent::Value(DeltaPortModeConfig::IoLink(DeltaIoLinkConfig {
                cycle_time: Some(5000),
            })),
        };

        port_mode.apply_delta(&delta);

        // Variant should change and config should update
        match port_mode {
            PortMode::IoLink(config) => {
                assert_eq!(config.cycle_time, 5000);
            }
            _ => panic!("Expected IoLink variant"),
        }
    }

    // =========================================================================
    // into_partial_reported Tests
    // =========================================================================

    #[test]
    fn test_adjacently_tagged_into_partial_reported_mode_change() {
        use crate::shadows::ShadowNode;
        // When mode changes, full reported should be returned
        let mut port_mode = PortMode::Inactive;
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Sio),
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };
        port_mode.apply_delta(&delta);

        let reported = port_mode.into_partial_reported(&delta);
        let json = serde_json::to_string(&reported).unwrap();

        // Mode changed, so full state should be reported (same as into_reported)
        assert!(json.contains("\"mode\""));
        assert!(json.contains("\"sio\""));
        assert!(json.contains("\"config\""));
        assert!(json.contains("\"polarity\""));
    }

    #[test]
    fn test_adjacently_tagged_into_partial_reported_config_only() {
        use crate::shadows::ShadowNode;
        // When only config changes (no mode change), the adjacently-tagged enum
        // still reports its full state (mode + config) because that's how
        // AWS expects it. The optimization happens at the parent struct level.
        let mut port_mode = PortMode::Sio(SioConfig { polarity: false });
        let delta = DeltaPortMode {
            mode: DeltaMode::Absent,
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };
        port_mode.apply_delta(&delta);

        let partial = port_mode.into_partial_reported(&delta);
        let partial_json = serde_json::to_string(&partial).unwrap();

        // Adjacently-tagged enums always report complete state (mode + config)
        // since that's how AWS expects the serialization format
        assert!(partial_json.contains("\"mode\""));
        assert!(partial_json.contains("\"polarity\""));
    }

    // Test the real optimization: struct-level partial reporting with nested adjacently-tagged enum
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct ConfigWithAdjacent {
        pub simple_field: u32,
        pub adjacent: PortMode,
    }

    #[test]
    fn test_struct_with_adjacent_partial_reported() {
        use crate::shadows::ShadowNode;

        let mut config = ConfigWithAdjacent {
            simple_field: 100,
            adjacent: PortMode::Sio(SioConfig { polarity: false }),
        };

        // Delta only changes the adjacent field (config portion)
        let delta = DeltaConfigWithAdjacent {
            simple_field: None,
            adjacent: Some(DeltaPortMode {
                mode: DeltaMode::Absent,
                config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                    polarity: Some(true),
                })),
            }),
        };
        config.apply_delta(&delta);

        let partial = config.into_partial_reported(&delta);
        let partial_json = serde_json::to_string(&partial).unwrap();

        // Partial should ONLY have adjacent (the field that was in delta)
        assert!(
            !partial_json.contains("\"simple_field\""),
            "partial should NOT have simple_field"
        );
        assert!(
            partial_json.contains("\"adjacent\""),
            "partial should have adjacent"
        );
        assert!(
            partial_json.contains("\"mode\""),
            "adjacent's mode should be present"
        );
        assert!(
            partial_json.contains("\"polarity\""),
            "adjacent's polarity should be present"
        );
    }

    #[test]
    fn test_struct_into_partial_reported_only_delta_fields() {
        use crate::shadows::ShadowNode;
        // Test with IoLinkConfig which has cycle_time field
        let mut config = IoLinkConfig { cycle_time: 1000 };
        let delta = DeltaIoLinkConfig {
            cycle_time: Some(2000),
        };
        config.apply_delta(&delta);

        let partial = config.into_partial_reported(&delta);
        let partial_json = serde_json::to_string(&partial).unwrap();

        // Partial should have cycle_time since it was in delta
        assert!(partial_json.contains("\"cycle_time\""));
    }

    // Multi-field struct for testing partial reported
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct MultiFieldConfig {
        pub alpha: u32,
        pub beta: u32,
        pub gamma: bool,
    }

    #[test]
    fn test_struct_into_partial_reported_excludes_unchanged_fields() {
        use crate::shadows::ShadowNode;

        let mut config = MultiFieldConfig {
            alpha: 1,
            beta: 2,
            gamma: true,
        };

        // Delta only changes alpha
        let delta = DeltaMultiFieldConfig {
            alpha: Some(10),
            beta: None,
            gamma: None,
        };
        config.apply_delta(&delta);

        let partial = config.into_partial_reported(&delta);
        let partial_json = serde_json::to_string(&partial).unwrap();

        // Partial should ONLY have alpha (the field that was in delta)
        assert!(
            partial_json.contains("\"alpha\""),
            "partial should have alpha"
        );
        assert!(
            !partial_json.contains("\"beta\""),
            "partial should NOT have beta"
        );
        assert!(
            !partial_json.contains("\"gamma\""),
            "partial should NOT have gamma"
        );
    }

    // =========================================================================
    // Commit GC: adjacently-tagged enum variant data preserved
    // =========================================================================

    #[shadow_root(name = "port")]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct PortShadow {
        pub mode: PortMode,
    }

    #[tokio::test]
    async fn test_commit_preserves_inactive_adjacently_tagged_variant() {
        // PortMode is Sio but IoLink data exists in KV from a previous variant.
        // commit() should keep the IoLink data (valid keys) and remove the orphan.
        let kv = setup_kv(&[
            (
                "port/__schema_hash__",
                &0xDEADBEEFu64.to_le_bytes(), // different hash to allow commit
            ),
            ("port/mode/_variant", b"sio"),
            ("port/mode/sio/polarity", &encode(true)),
            ("port/mode/iolink/cycle_time", &encode(2000u16)),
            ("port/stale_field", &encode(99u32)), // orphan
        ])
        .await;
        let mqtt = MockMqttClient::new("test-client");

        let shadow = Shadow::<PortShadow, _, _>::new(&kv, &mqtt);
        shadow.load().await.unwrap();
        shadow.commit().await.unwrap();

        // Inactive IoLink variant data preserved
        assert!(kv_has_key(&kv, "port/mode/iolink/cycle_time").await);
        // Active Sio variant data preserved
        assert!(kv_has_key(&kv, "port/mode/sio/polarity").await);
        assert!(kv_has_key(&kv, "port/mode/_variant").await);
        // Orphan removed
        assert!(!kv_has_key(&kv, "port/stale_field").await);
    }

    // =========================================================================
    // Migration: _variant key persisted after migration load
    // =========================================================================

    #[tokio::test]
    async fn test_migration_persists_variant_keys() {
        use crate::shadows::store::StateStore;

        // 1. First boot: load + commit writes hash and _variant
        let kv = empty_kv();
        let mqtt = MockMqttClient::new("test-client");
        let shadow = Shadow::<PortShadow, _, _>::new(&kv, &mqtt);

        let result = shadow.load().await.unwrap();
        assert!(result.first_boot);
        shadow.commit().await.unwrap();

        // _variant should exist after first boot
        assert!(kv_has_key(&kv, "port/mode/_variant").await);

        // 2. Simulate schema migration: overwrite hash with a different value
        kv.store("port/__schema_hash__", &0xDEAD_BEEFu64.to_le_bytes())
            .await
            .unwrap();

        // 3. load() again → triggers migration path
        let result = shadow.load().await.unwrap();
        assert!(result.schema_changed);

        // 4. _variant key must exist after migration load (the fix)
        assert!(
            kv_has_key(&kv, "port/mode/_variant").await,
            "_variant must be persisted after migration load"
        );

        // 5. Set state to Sio via apply_json_delta (includes parse + persist)
        let json_set_sio = br#"{"mode": {"mode": "sio", "config": {"polarity": false}}}"#;
        <FileKVStore as StateStore<PortShadow>>::apply_json_delta(&kv, "port", json_set_sio)
            .await
            .unwrap();

        // Verify _variant is now "sio"
        let mut buf = [0u8; 256];
        let val = kv
            .fetch("port/mode/_variant", &mut buf)
            .await
            .unwrap()
            .expect("_variant should exist");
        assert_eq!(core::str::from_utf8(val).unwrap(), "sio");

        // 6. Config-only delta (no tag) — resolver must find "sio" from KV
        let json_config_only = br#"{"mode": {"config": {"polarity": true}}}"#;
        let delta = <FileKVStore as StateStore<PortShadow>>::apply_json_delta(
            &kv,
            "port",
            json_config_only,
        )
        .await
        .unwrap();

        // The resolver should have filled in Sio from KV
        let mode_delta = delta.mode.as_ref().expect("mode delta should be present");
        assert_eq!(
            mode_delta.mode,
            DeltaMode::Known(PortModeVariant::Sio),
            "resolver should resolve Sio from KV"
        );

        // Verify the polarity was updated in KV
        let val = kv
            .fetch("port/mode/sio/polarity", &mut buf)
            .await
            .unwrap()
            .expect("polarity should be persisted");
        let polarity: bool = postcard::from_bytes(val).unwrap();
        assert!(polarity, "polarity should be true after config-only delta");
    }

    // =========================================================================
    // desired_cleanup tests
    // =========================================================================

    #[test]
    fn test_adjacently_tagged_desired_cleanup_data_to_unit() {
        use crate::shadows::ShadowNode;

        // Switch from Sio to Inactive
        let mut port_mode = PortMode::Sio(SioConfig { polarity: true });
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Inactive),
            config: DeltaContent::Absent,
        };
        port_mode.apply_delta(&delta);

        // After apply, state is Inactive. desired_cleanup should null all data variant fields.
        let cleanup = port_mode.desired_cleanup(&delta);
        assert!(
            cleanup.is_some(),
            "cleanup should be Some for variant switch"
        );

        let cleanup = cleanup.unwrap();
        assert!(cleanup.mode.is_absent(), "cleanup should not re-set mode");
        match &cleanup.config {
            DeltaContent::NullFields(field_slices) => {
                let all_fields: Vec<&str> = field_slices
                    .iter()
                    .flat_map(|s| s.iter().copied())
                    .collect();
                assert!(
                    all_fields.contains(&"polarity"),
                    "should null polarity (from SioConfig)"
                );
                assert!(
                    all_fields.contains(&"cycle_time"),
                    "should null cycle_time (from IoLinkConfig)"
                );
            }
            _ => panic!("Expected NullFields"),
        }
    }

    #[test]
    fn test_adjacently_tagged_desired_cleanup_serialization() {
        use crate::shadows::ShadowNode;

        // Switch from Sio to IoLink — cleanup should null SioConfig's polarity
        let mut port_mode = PortMode::Sio(SioConfig { polarity: true });
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::IoLink),
            config: DeltaContent::Value(DeltaPortModeConfig::IoLink(DeltaIoLinkConfig {
                cycle_time: Some(5000),
            })),
        };
        port_mode.apply_delta(&delta);

        let cleanup = port_mode.desired_cleanup(&delta).unwrap();
        let json = serde_json::to_string(&cleanup).unwrap();

        // cleanup.config should serialize polarity as null
        assert!(
            json.contains("\"polarity\":null"),
            "cleanup JSON should contain polarity:null, got: {}",
            json
        );
        // cycle_time should NOT be nulled (it's IoLink's own field)
        assert!(
            !json.contains("\"cycle_time\":null"),
            "cleanup JSON should NOT null cycle_time, got: {}",
            json
        );
    }

    #[test]
    fn test_adjacently_tagged_desired_cleanup_no_mode_change() {
        use crate::shadows::ShadowNode;

        // Config-only delta (no variant switch)
        let mut port_mode = PortMode::Sio(SioConfig { polarity: false });
        let delta = DeltaPortMode {
            mode: DeltaMode::Absent,
            config: DeltaContent::Value(DeltaPortModeConfig::Sio(DeltaSioConfig {
                polarity: Some(true),
            })),
        };
        port_mode.apply_delta(&delta);

        let cleanup = port_mode.desired_cleanup(&delta);
        assert!(
            cleanup.is_none(),
            "no cleanup needed when mode doesn't change"
        );
    }

    #[test]
    fn test_adjacently_tagged_desired_cleanup_data_to_data() {
        use crate::shadows::ShadowNode;

        // Switch from Sio to IoLink
        let mut port_mode = PortMode::Sio(SioConfig { polarity: true });
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::IoLink),
            config: DeltaContent::Value(DeltaPortModeConfig::IoLink(DeltaIoLinkConfig {
                cycle_time: Some(2000),
            })),
        };
        port_mode.apply_delta(&delta);

        // After apply, state is IoLink. Should null SioConfig fields but not IoLinkConfig fields.
        let cleanup = port_mode.desired_cleanup(&delta).unwrap();
        match &cleanup.config {
            DeltaContent::NullFields(field_slices) => {
                let all_fields: Vec<&str> = field_slices
                    .iter()
                    .flat_map(|s| s.iter().copied())
                    .collect();
                assert!(
                    all_fields.contains(&"polarity"),
                    "should null polarity (Sio's field)"
                );
                assert!(
                    !all_fields.contains(&"cycle_time"),
                    "should NOT null cycle_time (IoLink's own field)"
                );
            }
            _ => panic!("Expected NullFields"),
        }
    }

    #[tokio::test]
    async fn test_unknown_variant_fallback_vs_absent() {
        use crate::shadows::{NullResolver, ShadowNode};

        let json = br#"{"mode": "future_mode"}"#;

        // With resolver: falls back to current variant
        let store = InMemory::<LenientPortMode>::new();
        store
            .set_state("/test", &LenientPortMode::Inactive)
            .await
            .unwrap();
        let resolver = store.resolver("/test");
        let delta = LenientPortMode::parse_delta(json, "", &resolver)
            .await
            .unwrap();
        assert_eq!(
            delta.mode,
            DeltaMode::Fallback(LenientPortModeVariant::Inactive)
        );

        // Without resolver: mode is absent
        let delta = LenientPortMode::parse_delta(json, "", &NullResolver)
            .await
            .unwrap();
        assert!(delta.mode.is_absent());
    }

    #[test]
    fn test_desired_cleanup_fallback_includes_mode_known_excludes() {
        use crate::shadows::ShadowNode;

        // Fallback mode → cleanup includes mode (to overwrite invalid desired)
        let mut pm = PortMode::Sio(SioConfig { polarity: true });
        let delta = DeltaPortMode {
            mode: DeltaMode::Fallback(PortModeVariant::Inactive),
            config: DeltaContent::Absent,
        };
        pm.apply_delta(&delta);
        let cleanup = pm.desired_cleanup(&delta).unwrap();
        assert_eq!(cleanup.mode, DeltaMode::Fallback(PortModeVariant::Inactive));

        // Known mode → cleanup excludes mode (current behavior)
        let mut pm = PortMode::Sio(SioConfig { polarity: true });
        let delta = DeltaPortMode {
            mode: DeltaMode::Known(PortModeVariant::Inactive),
            config: DeltaContent::Absent,
        };
        pm.apply_delta(&delta);
        let cleanup = pm.desired_cleanup(&delta).unwrap();
        assert!(cleanup.mode.is_absent());
    }

    // =========================================================================
    // Opaque newtype variants in adjacently-tagged enums
    // =========================================================================
    //
    // Variant fields carrying primitive-like (leaf) types must be marked
    // `#[shadow_attr(opaque)]`. The attribute drives both wire shape (scalar
    // under the content key) and the From-impl gating that avoids the E0119
    // collision when `<T as ShadowNode>::Reported` collapses to `T`.

    // Opaque-only enum: one data variant carrying an opaque string, plus a
    // unit variant. Wire format must be flat:
    // {"kind":"named","value":"hello"} or {"kind":"empty"} (no nested content
    // map, no "value":{} on the unit variant).
    #[shadow_node]
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    #[serde(tag = "kind", content = "value", rename_all = "lowercase")]
    pub enum OpaqueEnum {
        Named(#[shadow_attr(opaque)] heapless::String<32>),
        #[default]
        Empty,
    }

    fn hs<const N: usize>(s: &str) -> heapless::String<N> {
        heapless::String::try_from(s).unwrap()
    }

    #[test]
    fn test_opaque_string_variant_serializes_flat() {
        let reported = ReportedOpaqueEnum::Named(hs::<32>("hello"));
        let json = serde_json::to_string(&reported).unwrap();
        assert_eq!(json, r#"{"kind":"named","value":"hello"}"#);
    }

    #[test]
    fn test_opaque_unit_variant_serializes_without_content_key() {
        let reported = ReportedOpaqueEnum::Empty;
        let json = serde_json::to_string(&reported).unwrap();
        assert_eq!(json, r#"{"kind":"empty"}"#);
    }

    #[tokio::test]
    async fn test_opaque_string_variant_parse_delta_and_apply() {
        use crate::shadows::{NullResolver, ShadowNode};

        let json = br#"{"kind":"named","value":"hello"}"#;
        let delta = OpaqueEnum::parse_delta(json, "", &NullResolver)
            .await
            .unwrap();
        assert_eq!(delta.mode, DeltaMode::Known(OpaqueEnumVariant::Named));

        let mut state = OpaqueEnum::Empty;
        state.apply_delta(&delta);
        assert_eq!(state, OpaqueEnum::Named(hs::<32>("hello")));
    }

    #[tokio::test]
    async fn test_opaque_unit_variant_parse_delta_and_apply() {
        use crate::shadows::{NullResolver, ShadowNode};

        let json = br#"{"kind":"empty"}"#;
        let delta = OpaqueEnum::parse_delta(json, "", &NullResolver)
            .await
            .unwrap();
        assert_eq!(delta.mode, DeltaMode::Known(OpaqueEnumVariant::Empty));
        assert!(matches!(delta.config, DeltaContent::Absent));

        let mut state = OpaqueEnum::Named(hs::<32>("xxx"));
        state.apply_delta(&delta);
        assert_eq!(state, OpaqueEnum::Empty);
    }

    // Generic struct variant for the mixed-shape test, decoupled from any
    // domain-specific test fixture in this file.
    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct ToggleConfig {
        pub enabled: bool,
    }

    // Mixed enum: one opaque variant, one struct variant, plus a unit
    // variant. Both shapes must serialize/parse correctly under the same
    // content key.
    #[shadow_node]
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    #[serde(tag = "kind", content = "data", rename_all = "lowercase")]
    pub enum MixedEnum {
        Label(#[shadow_attr(opaque)] heapless::String<16>),
        Toggle(ToggleConfig),
        #[default]
        None,
    }

    // Primitive opaque (u32) — confirms `#[shadow_attr(opaque)]` works on
    // primitive types as well as heapless strings.
    #[shadow_node]
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    #[serde(tag = "kind", content = "value", rename_all = "lowercase")]
    pub enum IntEnum {
        #[default]
        None,
        Number(#[shadow_attr(opaque)] u32),
    }

    #[test]
    fn test_primitive_opaque_variant_serializes_flat() {
        let r = ReportedIntEnum::Number(42);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"kind":"number","value":42}"#
        );
        let none = ReportedIntEnum::None;
        // No non-opaque siblings, so unit variant emits no content key.
        assert_eq!(serde_json::to_string(&none).unwrap(), r#"{"kind":"none"}"#);
    }

    #[test]
    fn test_mixed_opaque_and_struct_variants_serialize() {
        let opaque = ReportedMixedEnum::Label(hs::<16>("hello"));
        let json = serde_json::to_string(&opaque).unwrap();
        assert_eq!(json, r#"{"kind":"label","data":"hello"}"#);

        let struct_v = ReportedMixedEnum::Toggle(ReportedToggleConfig {
            enabled: Some(true),
        });
        let struct_json = serde_json::to_string(&struct_v).unwrap();
        assert!(struct_json.contains(r#""kind":"toggle""#));
        assert!(struct_json.contains(r#""enabled":true"#));

        let unit = ReportedMixedEnum::None;
        let unit_json = serde_json::to_string(&unit).unwrap();
        // None should null-pad the only non-opaque sibling (Toggle) so AWS
        // clears stale fields when switching from Toggle to None.
        assert!(unit_json.contains(r#""kind":"none""#));
        assert!(unit_json.contains(r#""enabled":null"#));
    }

    #[shadow_node]
    #[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize, MaxSize)]
    pub struct LimitConfig {
        pub enabled: bool,
        pub limit: u32,
    }

    #[shadow_node]
    #[derive(Debug, Clone, Default, PartialEq, Serialize)]
    #[serde(tag = "kind", content = "data", rename_all = "lowercase")]
    pub enum SharedFieldEnum {
        Toggle(ToggleConfig),
        Limit(LimitConfig),
        #[default]
        None,
    }

    #[test]
    fn test_sibling_field_sharing_a_name_with_the_active_variant_is_not_nulled() {
        let limit = ReportedSharedFieldEnum::Limit(ReportedLimitConfig {
            enabled: Some(true),
            limit: Some(3),
        });
        assert_eq!(
            serde_json::to_string(&limit).unwrap(),
            r#"{"kind":"limit","data":{"enabled":true,"limit":3}}"#
        );

        let toggle = ReportedSharedFieldEnum::Toggle(ReportedToggleConfig {
            enabled: Some(false),
        });
        assert_eq!(
            serde_json::to_string(&toggle).unwrap(),
            r#"{"kind":"toggle","data":{"enabled":false,"limit":null}}"#
        );

        // Left out by the active variant, a shared field is still not nulled.
        let unreported = ReportedSharedFieldEnum::Toggle(ReportedToggleConfig { enabled: None });
        assert_eq!(
            serde_json::to_string(&unreported).unwrap(),
            r#"{"kind":"toggle","data":{"limit":null}}"#
        );
    }

    #[tokio::test]
    async fn test_mixed_parse_delta_opaque_then_struct() {
        use crate::shadows::{NullResolver, ShadowNode};

        let opaque_json = br#"{"kind":"label","data":"abc"}"#;
        let delta = MixedEnum::parse_delta(opaque_json, "", &NullResolver)
            .await
            .unwrap();
        let mut state = MixedEnum::None;
        state.apply_delta(&delta);
        assert_eq!(state, MixedEnum::Label(hs::<16>("abc")));

        let struct_json = br#"{"kind":"toggle","data":{"enabled":true}}"#;
        let delta = MixedEnum::parse_delta(struct_json, "", &NullResolver)
            .await
            .unwrap();
        state.apply_delta(&delta);
        assert_eq!(state, MixedEnum::Toggle(ToggleConfig { enabled: true }));
    }

    // Compile-only check: both arms of the From-impl gating are exercised.
    // `Toggle(ToggleConfig)` (no `#[shadow_attr(opaque)]`) emits
    // `From<<ToggleConfig as ShadowNode>::Reported>` — the projection arm.
    // `Label(#[shadow_attr(opaque)] heapless::String<16>)` emits
    // `From<heapless::String<16>>` directly, which is what dodges the E0119
    // collision when the projection would normalize to `Self`.
    #[test]
    fn test_from_impls_emitted_for_all_data_variants() {
        let _: ReportedMixedEnum = ReportedToggleConfig {
            enabled: Some(true),
        }
        .into();
        let _: ReportedMixedEnum = hs::<16>("hello").into();
    }
}

// =========================================================================
// Commit GC: map entries preserved, orphaned keys removed
// =========================================================================

#[shadow_root(name = "dev")]
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
struct MapShadow {
    label: heapless::String<8>,
    ports: heapless::LinearMap<heapless::String<4>, u32, 4>,
}

/// Regression: acknowledging a map-entry `"unset"` delta must null the key in
/// BOTH sections of the update — `reported` (so AWS deletes the stale entry;
/// otherwise re-adding an identical entry later produces no delta and the
/// device never sees it) and `desired` (so the `"unset"` tombstone doesn't
/// linger as a permanent pending delta). These are exactly the two values
/// `apply_delta_and_ack` passes to `update_shadow`.
#[tokio::test]
async fn test_map_unset_ack_nulls_reported_and_desired() {
    use crate::shadows::NullResolver;

    let mut state = MapShadow::default();
    let _ = state
        .ports
        .insert(heapless::String::try_from("p1").unwrap(), 100u32);

    let delta = MapShadow::parse_delta(br#"{"ports":{"p1":"unset"}}"#, "", &NullResolver)
        .await
        .unwrap();
    state.apply_delta(&delta);
    assert!(state.ports.is_empty(), "entry must be removed locally");

    let reported = state.into_partial_reported(&delta);
    let json = serde_json_core::to_string::<_, 256>(&reported).unwrap();
    assert_eq!(json.as_str(), r#"{"ports":{"p1":null}}"#);

    let cleanup = state
        .desired_cleanup(&delta)
        .expect("unset tombstone must be cleaned from desired");
    let json = serde_json_core::to_string::<_, 256>(&cleanup).unwrap();
    assert_eq!(json.as_str(), r#"{"ports":{"p1":null}}"#);
}

#[tokio::test]
async fn test_commit_preserves_map_entries_and_removes_orphans() {
    // Populate a LinearMap with two entries plus an orphaned key from old schema
    let kv = setup_kv(&[
        (
            "dev/__schema_hash__",
            &0xDEADBEEFu64.to_le_bytes(), // different hash
        ),
        (
            "dev/label",
            &encode(heapless::String::<8>::try_from("hello").unwrap()),
        ),
        ("dev/ports/__n__", &encode(2u16)),
        (
            "dev/ports/__k/0",
            &encode(heapless::String::<4>::try_from("p1").unwrap()),
        ),
        (
            "dev/ports/__k/1",
            &encode(heapless::String::<4>::try_from("p2").unwrap()),
        ),
        ("dev/ports/p1", &encode(100u32)),
        ("dev/ports/p2", &encode(200u32)),
        ("dev/old_field", &encode(42u32)), // orphan from previous schema
    ])
    .await;
    let mqtt = MockMqttClient::new("test-client");

    let shadow = Shadow::<MapShadow, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();
    shadow.commit().await.unwrap();

    // Map infrastructure preserved
    assert!(kv_has_key(&kv, "dev/ports/__n__").await);
    assert!(kv_has_key(&kv, "dev/ports/__k/0").await);
    assert!(kv_has_key(&kv, "dev/ports/__k/1").await);
    assert!(kv_has_key(&kv, "dev/ports/p1").await);
    assert!(kv_has_key(&kv, "dev/ports/p2").await);
    // Leaf field preserved
    assert!(kv_has_key(&kv, "dev/label").await);
    // Orphan removed
    assert!(!kv_has_key(&kv, "dev/old_field").await);
}

// =========================================================================
// Cancellation safety
// =========================================================================

/// Regression test for a cancellation-safety hang in `wait_delta`.
///
/// The first call to `wait_delta` walks a multi-step sequence:
///   1. subscribe to the delta topic
///   2. cache the subscription in `Shadow::subscription`
///   3. publish `get` and await `get/accepted`
///   4. apply the delta locally and acknowledge via `update`
///
/// Previously, step 2 happened before step 3 completed. If the future was
/// cancelled between subscribe and ack (e.g. because a sibling branch of a
/// `tokio::select!` fired first), the subscription stayed installed but no
/// initial sync had run. Every subsequent `wait_delta` call would then see
/// the cached subscription and take the fast-path branch, blocking forever
/// on a delta topic that only fires when cloud `desired` changes —
/// permanent desync without any error signal.
///
/// Invariant asserted here: after a cancelled `wait_delta`, the cached
/// subscription must be cleared so the next caller re-runs initial sync.
#[tokio::test]
async fn test_wait_delta_cancellation_clears_cached_subscription() {
    use core::time::Duration;

    let kv = InMemory::<SimpleConfig>::new();
    let mqtt = MockMqttClient::new("test-client");
    let shadow = Shadow::<SimpleConfig, _, _>::new(&kv, &mqtt);
    shadow.load().await.unwrap();

    // Sanity check: fresh shadow has no cached subscription.
    assert!(shadow.subscription.lock().await.is_none());

    // `MockSubscription::next_message` pends forever, so `wait_delta` hangs
    // inside `get_shadow_from_cloud` after caching the subscription. Time
    // out to simulate an outer `select!` cancelling the future.
    let result = tokio::time::timeout(Duration::from_millis(20), shadow.wait_delta()).await;
    assert!(
        result.is_err(),
        "wait_delta should have been cancelled by the timeout"
    );

    // Without the drop-guard this assertion fails: the subscription was
    // cached by step 2 and never cleared on cancellation.
    assert!(
        shadow.subscription.lock().await.is_none(),
        "subscription must be cleared after cancellation so the next \
         wait_delta call redoes the full initial sync instead of \
         blocking on the delta topic",
    );
}
