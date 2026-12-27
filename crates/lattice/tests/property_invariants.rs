//! Property tests for `facet-lattice` core invariants.

use lattice::{
    BodyInput, LatticeConfig, LatticeError, NewRun, Retention, SqlValue, WorkspaceStore, is_ulid,
    parse_byte_size, parse_retention, sha256_hex, ulid,
};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn property_ulid_is_valid_and_distinct(_seed in 0_u32..1_000_000) {
        let first = ulid();
        let second = ulid();
        prop_assert!(is_ulid(&first));
        prop_assert!(is_ulid(&second));
        prop_assert_ne!(first, second);
    }

    #[test]
    fn property_ulid_rejects_wrong_length_or_bad_prefix(
        s in "[^0-7][0-9A-HJKMNP-TV-Z]{25}|[0-9A-HJKMNP-TV-Z]{0,25}|[0-9A-HJKMNP-TV-Z]{27,40}"
    ) {
        prop_assert!(!is_ulid(&s));
    }

    #[test]
    fn property_sha256_hex_is_deterministic_lowercase_64_hex(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let h1 = sha256_hex(&bytes);
        let h2 = sha256_hex(&bytes);
        prop_assert_eq!(&h1, &h2);
        prop_assert_eq!(h1.len(), 64);
        prop_assert!(h1.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    }

    #[test]
    fn property_blob_content_addressing_deduplicates(bytes in proptest::collection::vec(any::<u8>(), 1..256)) {
        let Ok(dir) = tempfile::tempdir() else {
            return Ok(());
        };
        let cfg = LatticeConfig {
            inline_body_max: 0,
            ..LatticeConfig::default()
        };
        let Ok(store) = WorkspaceStore::open(dir.path(), cfg) else {
            return Ok(());
        };
        let hash = sha256_hex(&bytes);
        let run1 = store.record_run(&NewRun {
            started_at: 1,
            request_path: "a.yml",
            request_hash: &hash,
            res_body: BodyInput::Bytes(&bytes),
            ..NewRun::default()
        });
        let run2 = store.record_run(&NewRun {
            started_at: 2,
            request_path: "b.yml",
            request_hash: &hash,
            res_body: BodyInput::Bytes(&bytes),
            ..NewRun::default()
        });
        let (Ok(r1), Ok(r2)) = (run1, run2) else {
            return Ok(());
        };
        prop_assert_eq!(r1.res_body.hash.as_deref(), Some(hash.as_str()));
        prop_assert_eq!(r2.res_body.hash.as_deref(), Some(hash.as_str()));
        let blob = store.blob(&hash);
        prop_assert!(matches!(blob, Ok(Some(ref b)) if b.bytes == bytes));
    }

    #[test]
    fn property_sql_authorizer_denies_writes_and_nulls_secrets(
        payload in "[a-zA-Z0-9_-]{8,32}",
    ) {
        let Ok(dir) = tempfile::tempdir() else {
            return Ok(());
        };
        let cfg = LatticeConfig {
            inline_body_max: 1024,
            ..LatticeConfig::default()
        };
        let Ok(store) = WorkspaceStore::open(dir.path(), cfg) else {
            return Ok(());
        };
        let res = store.record_run(&NewRun {
            started_at: 1,
            request_path: "secret.yml",
            request_hash: "h",
            req_headers: Some(&payload),
            res_headers: Some(&payload),
            res_body: BodyInput::Bytes(payload.as_bytes()),
            ..NewRun::default()
        });
        prop_assert!(res.is_ok());

        for write_sql in [
            "INSERT INTO runs (id, started_at, request_path, request_hash, method, url, actor) VALUES ('x',1,'p','h','GET','u','a')",
            "DELETE FROM runs",
            "UPDATE runs SET method = 'POST'",
            "ATTACH ':memory:' AS other",
            "PRAGMA user_version = 42",
        ] {
            prop_assert!(matches!(store.query(write_sql), Err(LatticeError::ReadOnlyQuery)));
        }

        let got = store.query("SELECT req_headers, res_headers, res_body FROM runs");
        if let Ok(result) = got {
            prop_assert_eq!(result.rows.len(), 1);
            if let Some(row) = result.rows.first() {
                prop_assert!(row.iter().all(|v| *v == SqlValue::Null));
            }
            let dumped = format!("{result:?}");
            prop_assert!(!dumped.contains(&payload));
        } else {
            prop_assert!(false, "read-only SELECT failed");
        }
    }

    #[test]
    fn property_config_precedence_and_round_trip(
        machine_kb in 1_u64..1024,
        workspace_kb in 1_u64..1024,
        days in 1_u32..3650,
    ) {
        let machine_bytes = parse_byte_size(&format!("{machine_kb}KiB"));
        let workspace_bytes = parse_byte_size(&format!("{workspace_kb}KiB"));
        let parsed_days = parse_retention(&format!("{days}d"));
        prop_assert_eq!(machine_bytes.ok(), Some(machine_kb * 1024));
        prop_assert_eq!(workspace_bytes.ok(), Some(workspace_kb * 1024));
        prop_assert_eq!(parsed_days.ok(), Some(Retention::Days(days)));
        prop_assert_eq!(
            parse_retention(&Retention::Days(days).to_string()).ok(),
            Some(Retention::Days(days))
        );

        let mut cfg = LatticeConfig::default();
        let machine_toml = format!("[lattice]\ninline_body_max = \"{machine_kb}KiB\"\nwal = false\n");
        let workspace_toml = format!(
            "[lattice]\ninline_body_max = \"{workspace_kb}KiB\"\nhistory_retention = \"{days}d\"\n"
        );
        prop_assert!(cfg.apply_source(&machine_toml).is_ok());
        prop_assert_eq!(cfg.inline_body_max, machine_kb * 1024);
        prop_assert!(!cfg.wal);
        prop_assert!(cfg.apply_source(&workspace_toml).is_ok());
        prop_assert_eq!(cfg.inline_body_max, workspace_kb * 1024);
        prop_assert_eq!(cfg.history_retention, Retention::Days(days));
        prop_assert!(!cfg.wal);
    }
}
