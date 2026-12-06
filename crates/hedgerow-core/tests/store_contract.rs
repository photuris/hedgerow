//! Store contract tests adopted from the task 001 review: WAL, rollback,
//! duplicate channel secrets, and node-scoped read markers.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hedgerow_core::{model::*, store::Store};

fn incoming(idx: u8) -> NewMessage {
    NewMessage {
        thread: ThreadId::Channel(idx),
        direction: Direction::In,
        sender: Some("x".into()),
        text: "body".into(),
        sender_ts: 1,
        received_at: 1,
        path_len: None,
        snr: None,
        status: DeliveryStatus::Received,
    }
}
fn contact(key: &str, name: &str) -> Contact {
    Contact {
        public_key: key.into(),
        name: name.into(),
        kind: ContactKind::Chat,
        path_len: -1,
        last_advert: 0,
        lat: 0,
        lon: 0,
        last_modified: 0,
    }
}
#[test]
fn wal_is_enabled() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("db");
    let s = Store::open(&p).unwrap();
    let conn = rusqlite::Connection::open(&p).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(s);
}
#[test]
fn duplicate_secret_rows_resolve_to_lowest_slot() {
    let s = Store::open_memory().unwrap();
    s.replace_channels(
        "node",
        &[
            Channel {
                idx: 1,
                name: "a".into(),
                secret: [1; 16],
            },
            Channel {
                idx: 7,
                name: "b".into(),
                secret: [1; 16],
            },
        ],
    )
    .unwrap();
    let id = s.insert_message("node", &incoming(7)).unwrap().unwrap();
    assert_eq!(
        s.message("node", id).unwrap().unwrap().thread,
        ThreadId::Channel(1)
    );
    assert_eq!(
        s.messages("node", &ThreadId::Channel(1), 10).unwrap().len(),
        1
    );
    assert!(
        s.messages("node", &ThreadId::Channel(7), 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.unread_total("node").unwrap(), 1);
    assert_eq!(s.threads("node").unwrap().len(), 2);
    s.mark_read("node", &ThreadId::Channel(7)).unwrap();
    assert_eq!(s.unread_total("node").unwrap(), 0);
    s.replace_channels(
        "node",
        &[Channel {
            idx: 7,
            name: "b".into(),
            secret: [1; 16],
        }],
    )
    .unwrap();
    assert_eq!(
        s.message("node", id).unwrap().unwrap().thread,
        ThreadId::Channel(7)
    );
}
#[test]
fn replace_contacts_rolls_back_on_write_error() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("db");
    let s = Store::open(&p).unwrap();
    let old = vec![contact("old", "old")];
    s.replace_contacts("node", &old).unwrap();
    let conn = rusqlite::Connection::open(&p).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_contact BEFORE INSERT ON contacts WHEN NEW.name = 'bad' BEGIN SELECT RAISE(ABORT, 'reject'); END;").unwrap();
    assert!(
        s.replace_contacts("node", &[contact("ok", "ok"), contact("bad", "bad")])
            .is_err()
    );
    assert_eq!(s.contacts("node").unwrap(), old);
}
#[test]
fn replace_channels_rolls_back_on_duplicate_index() {
    let s = Store::open_memory().unwrap();
    let old = vec![Channel {
        idx: 1,
        name: "old".into(),
        secret: [1; 16],
    }];
    s.replace_channels("node", &old).unwrap();
    let dupe = Channel {
        idx: 2,
        name: "new".into(),
        secret: [2; 16],
    };
    assert!(s.replace_channels("node", &[dupe.clone(), dupe]).is_err());
    assert_eq!(s.channels("node").unwrap(), old);
}
#[test]
fn mark_all_read_includes_fallback_keys_and_is_node_scoped() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("db");
    let s = Store::open(&p).unwrap();
    let id = s.insert_message("node", &incoming(6)).unwrap().unwrap();
    let other = s.insert_message("other", &incoming(6)).unwrap().unwrap();
    s.replace_channels(
        "node",
        &[Channel {
            idx: 6,
            name: "occupant".into(),
            secret: [6; 16],
        }],
    )
    .unwrap();
    s.mark_all_read("node").unwrap();
    let conn = rusqlite::Connection::open(&p).unwrap();
    let last: i64 = conn
        .query_row(
            "SELECT last_read_id FROM thread_state WHERE node_id='node' AND thread_key='idx:6'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(last, id);
    let other_marker: i64 = conn.query_row("SELECT coalesce((SELECT last_read_id FROM thread_state WHERE node_id='other' AND thread_key='idx:6'),0)", [], |r| r.get(0)).unwrap();
    assert_eq!(other_marker, 0);
    assert!(other > id);
}

mod store_perf_and_fts_contract {
    use std::process::Command;

    use hedgerow_core::model::*;
    use hedgerow_core::store::Store;
    use rusqlite::{Connection, params};

    const NODE: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
    const OTHER: &str = "bb00000000000000000000000000000000000000000000000000000000000000";

    fn device(node_id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            node_id: node_id.to_string(),
            name: name.to_string(),
            tx_power: 20,
            max_tx_power: 22,
            radio_freq: 910_525,
            radio_bw: 62_500,
            sf: 7,
            cr: 5,
            manual_add_contacts: false,
            adv_loc_policy: 0,
            multi_acks: 0,
            telemetry_base: 0,
            telemetry_loc: 0,
            telemetry_env: 0,
            lat: 0,
            lon: 0,
            firmware: Some("1.3.6".into()),
            fw_build: None,
            model: Some("Test".into()),
            max_contacts: Some(255),
            max_channels: Some(8),
            battery_mv: Some(4100),
        }
    }

    fn make_contact(prefix12: &str, fill: char, name: &str) -> Contact {
        let mut key = prefix12.to_string();
        while key.len() < 64 {
            key.push(fill);
        }
        Contact {
            public_key: key,
            name: name.into(),
            kind: ContactKind::Chat,
            path_len: 1,
            last_advert: 100,
            lat: 0,
            lon: 0,
            last_modified: 100,
        }
    }

    fn msg(
        thread: ThreadId,
        direction: Direction,
        sender: Option<&str>,
        text: &str,
        ts: u32,
    ) -> NewMessage {
        NewMessage {
            thread,
            direction,
            sender: sender.map(str::to_string),
            text: text.into(),
            sender_ts: ts,
            received_at: i64::from(ts),
            path_len: Some(1),
            snr: Some(6.0),
            status: match direction {
                Direction::In => DeliveryStatus::Received,
                Direction::Out => DeliveryStatus::Sent,
            },
        }
    }

    #[test]
    fn snapshot_matches_threads_channels_device_and_unread_total() {
        let s = Store::open_memory().unwrap();

        // 0 threads, empty node, and whitespace-only node.
        let empty_snap = s.snapshot("").unwrap();
        assert_eq!(
            empty_snap,
            StoreSnapshot {
                threads: Vec::new(),
                channels: Vec::new(),
                device: None,
                unread_total: 0,
            }
        );

        let zero = s.snapshot(NODE).unwrap();
        assert_eq!(zero.threads, s.threads(NODE).unwrap());
        assert_eq!(zero.channels, s.channels(NODE).unwrap());
        assert_eq!(zero.device, s.device(NODE).unwrap());
        assert_eq!(zero.unread_total, s.unread_total(NODE).unwrap());
        assert!(zero.threads.is_empty());
        assert_eq!(zero.unread_total, 0);

        let ws = s.snapshot("   ").unwrap();
        assert!(ws.threads.is_empty());
        assert_eq!(ws.unread_total, 0);

        // Literal whitespace node_id matches only whitespace rows.
        s.insert_message(
            "   ",
            &msg(
                ThreadId::Contact("abcdef123456".into()),
                Direction::In,
                None,
                "ws",
                1,
            ),
        )
        .unwrap();
        let ws_after = s.snapshot("   ").unwrap();
        assert_eq!(ws_after.threads.len(), 1);
        assert_eq!(ws_after.unread_total, 1);
        assert!(s.snapshot(NODE).unwrap().threads.is_empty());

        // 1 thread (single channel) + device.
        let dev = device(NODE, "Primary");
        let ch0 = Channel {
            idx: 0,
            name: "#general".into(),
            secret: [0x11; 16],
        };
        s.save_device(&dev).unwrap();
        s.replace_channels(NODE, std::slice::from_ref(&ch0))
            .unwrap();
        s.insert_message(
            NODE,
            &msg(ThreadId::Channel(0), Direction::In, Some("Al"), "hello", 10),
        )
        .unwrap();

        let one = s.snapshot(NODE).unwrap();
        assert_eq!(one.threads, s.threads(NODE).unwrap());
        assert_eq!(one.channels, s.channels(NODE).unwrap());
        assert_eq!(one.device, s.device(NODE).unwrap());
        assert_eq!(one.unread_total, s.unread_total(NODE).unwrap());
        assert_eq!(one.threads.len(), 1);
        assert_eq!(one.unread_total, 1);

        // 2+ threads with competing node and duplicate channel secret across slots 1 & 7.
        let shared_secret = [0x55; 16];
        let channels = vec![
            Channel {
                idx: 1,
                name: "#shared-a".into(),
                secret: shared_secret,
            },
            Channel {
                idx: 7,
                name: "#shared-b".into(),
                secret: shared_secret,
            },
        ];
        let dm_prefix = "0a0b0c0d0e0f";
        let archived_prefix = "112233445566";
        s.replace_channels(NODE, &channels).unwrap();
        s.replace_contacts(NODE, &[make_contact(dm_prefix, '0', "Alice")])
            .unwrap();
        s.insert_message(
            NODE,
            &msg(
                ThreadId::Channel(1),
                Direction::In,
                Some("Bo"),
                "dup-chan",
                20,
            ),
        )
        .unwrap();
        s.insert_message(
            NODE,
            &msg(
                ThreadId::Contact(dm_prefix.into()),
                Direction::In,
                None,
                "dm-msg",
                21,
            ),
        )
        .unwrap();
        s.insert_message(
            NODE,
            &msg(
                ThreadId::Contact(archived_prefix.into()),
                Direction::In,
                None,
                "arch-msg",
                5,
            ),
        )
        .unwrap();
        s.archive(NODE, &ThreadId::Contact(archived_prefix.into()))
            .unwrap();

        // Competing node with same channel secret and contact prefix must not leak.
        s.save_device(&device(OTHER, "Other")).unwrap();
        s.replace_channels(OTHER, &channels).unwrap();
        s.insert_message(
            OTHER,
            &msg(
                ThreadId::Channel(1),
                Direction::In,
                Some("Eve"),
                "other",
                30,
            ),
        )
        .unwrap();
        s.insert_message(
            OTHER,
            &msg(
                ThreadId::Contact(dm_prefix.into()),
                Direction::In,
                None,
                "other-dm",
                31,
            ),
        )
        .unwrap();

        let snap = s.snapshot(NODE).unwrap();
        assert_eq!(snap.threads, s.threads(NODE).unwrap());
        assert_eq!(snap.channels, s.channels(NODE).unwrap());
        assert_eq!(snap.device, s.device(NODE).unwrap());
        assert_eq!(snap.unread_total, s.unread_total(NODE).unwrap());
        // Two channel slots + two DM threads (one archived).
        assert_eq!(snap.threads.len(), 4);
        assert_eq!(snap.threads[0].thread, ThreadId::Channel(1));
        assert_eq!(snap.threads[0].unread, 1);
        assert_eq!(snap.threads[1].thread, ThreadId::Channel(7));
        assert_eq!(snap.threads[1].unread, 1);
        // Shared channel secret counted once + 1 unread DM = 2 (NOT 3).
        assert_eq!(snap.unread_total, 2);
    }

    #[test]
    fn query_plans_and_vm_steps_prove_skip_scan_and_fts() {
        for rows_per_thread in [100u32, 2_000u32] {
            let s = Store::open_memory().unwrap();
            s.replace_channels(
                NODE,
                &[
                    Channel {
                        idx: 0,
                        name: "#a".into(),
                        secret: [1; 16],
                    },
                    Channel {
                        idx: 1,
                        name: "#b".into(),
                        secret: [2; 16],
                    },
                ],
            )
            .unwrap();

            let mut batch = Vec::with_capacity((rows_per_thread * 4) as usize);
            let mut ts = 1u32;

            for ch in [0u8, 1u8] {
                for i in 0..rows_per_thread {
                    let body = if i % 50 == 0 {
                        format!("repeater ping {i}")
                    } else {
                        format!("regular frame {i}")
                    };
                    batch.push(msg(
                        ThreadId::Channel(ch),
                        Direction::In,
                        Some("Al"),
                        &body,
                        ts,
                    ));
                    ts += 1;
                }
            }
            for peer in ["000000000001", "000000000002"] {
                for i in 0..rows_per_thread {
                    let body = if i % 50 == 0 {
                        format!("repeater dm {i}")
                    } else {
                        format!("regular dm {i}")
                    };
                    batch.push(msg(
                        ThreadId::Contact(peer.into()),
                        Direction::In,
                        None,
                        &body,
                        ts,
                    ));
                    ts += 1;
                }
            }

            s.insert_messages_batch(NODE, &batch).unwrap();
            // Mark read so unread scans only bounded rows; keep 2 unread on one DM.
            s.mark_read(NODE, &ThreadId::Channel(0)).unwrap();
            s.mark_read(NODE, &ThreadId::Channel(1)).unwrap();
            s.mark_read(NODE, &ThreadId::Contact("000000000001".into()))
                .unwrap();

            let reports = s.inspect_snapshot_queries(NODE).unwrap();
            let skip_next_reports: Vec<_> = reports
                .iter()
                .filter(|r| r.sql.contains("thread_key > ?3") || r.sql.contains("thread_kind > ?2"))
                .collect();
            assert!(
                skip_next_reports.len() >= 4,
                "expected skip-scan next-key and next-kind queries, got {} at {rows_per_thread} rows/thread",
                skip_next_reports.len()
            );

            for r in &skip_next_reports {
                assert!(
                    r.vm_steps < 150,
                    "skip-scan query exceeded 150 VM steps ({}) at {rows_per_thread} rows/thread:\nSQL: {}\nPLAN: {}",
                    r.vm_steps,
                    r.sql,
                    r.plan
                );
                assert!(
                    r.plan.contains("messages_thread_id") && !r.plan.contains("TEMP B-TREE"),
                    "skip-scan plan unexpected at {rows_per_thread} rows/thread:\n{}",
                    r.plan
                );
            }

            let unread_reports: Vec<_> = reports
                .iter()
                .filter(|r| r.sql.contains("direction = 'in'"))
                .collect();
            assert_eq!(unread_reports.len(), 4);
            for r in &unread_reports {
                assert!(
                    r.plan.contains("messages_thread_dir_id"),
                    "unread query did not use messages_thread_dir_id:\n{}",
                    r.plan
                );
            }

            let fts_report = s
                .inspect_search_query(NODE, "repeater", 50)
                .unwrap()
                .unwrap();
            assert!(
                fts_report.plan.contains("messages_fts"),
                "3+-char search did not use messages_fts:\n{}",
                fts_report.plan
            );

            let short_report = s.inspect_search_query(NODE, "re", 50).unwrap().unwrap();
            assert!(
                short_report.plan.contains("messages_node_id")
                    && !short_report.plan.contains("TEMP B-TREE")
                    && !short_report.plan.contains("messages_ack"),
                "2-char search plan unexpected:\n{}",
                short_report.plan
            );
        }
    }

    #[test]
    fn legacy_v3_migration_backfills_fts_triggers_and_warm_reopen_skips_ddl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy_v3_fts.db");
        let peer = "0a0b0c0d0e0f";

        // Create a pre-index, pre-FTS5 v3 database file.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
                 CREATE TABLE devices(node_id TEXT PRIMARY KEY, info_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 CREATE TABLE contacts(node_id TEXT NOT NULL, public_key TEXT NOT NULL, name TEXT NOT NULL, kind INTEGER NOT NULL, path_len INTEGER NOT NULL, last_advert INTEGER NOT NULL, lat INTEGER NOT NULL, lon INTEGER NOT NULL, last_modified INTEGER NOT NULL, PRIMARY KEY(node_id, public_key));
                 CREATE TABLE channels(node_id TEXT NOT NULL, idx INTEGER NOT NULL, name TEXT NOT NULL, secret_hex TEXT NOT NULL, PRIMARY KEY(node_id, idx));
                 CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, node_id TEXT NOT NULL, thread_kind TEXT NOT NULL, thread_key TEXT NOT NULL, direction TEXT NOT NULL, sender TEXT, text TEXT NOT NULL, sender_ts INTEGER NOT NULL, received_at INTEGER NOT NULL, path_len INTEGER, snr REAL, status TEXT NOT NULL, ack_tag BLOB);
                 CREATE UNIQUE INDEX messages_dedup ON messages(node_id, thread_kind, thread_key, direction, sender_ts, ifnull(sender, ''), text);
                 CREATE INDEX messages_ack ON messages(node_id, ack_tag);
                 CREATE TABLE thread_state(node_id TEXT NOT NULL, thread_kind TEXT NOT NULL, thread_key TEXT NOT NULL, last_read_id INTEGER NOT NULL DEFAULT 0, notify TEXT NOT NULL DEFAULT 'default', archived_id INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(node_id, thread_kind, thread_key));
                 INSERT INTO meta(key, value) VALUES('schema_version', '3');",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, text, sender_ts, received_at, status) \
                 VALUES(?1, 'contact', ?2, 'in', NULL, 'legacy beacon alpha', 1, 1, 'received')",
                params![NODE, peer],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages(node_id, thread_kind, thread_key, direction, sender, text, sender_ts, received_at, status) \
                 VALUES(?1, 'contact', ?2, 'in', 'LegacySender', 'ordinary text', 2, 2, 'received')",
                params![NODE, peer],
            )
            .unwrap();
        }

        // Open migrates idempotently, backfills FTS5, and keeps schema_version = "3".
        let store = Store::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, "3");

        // Pre-existing rows are searchable via FTS5 immediately after migration.
        let legacy_hits = store.search(NODE, "beacon", 10).unwrap();
        assert_eq!(legacy_hits.len(), 1);
        assert_eq!(legacy_hits[0].text, "legacy beacon alpha");

        let sender_hits = store.search(NODE, "LegacySender", 10).unwrap();
        assert_eq!(sender_hits.len(), 1);
        assert_eq!(sender_hits[0].text, "ordinary text");

        // Post-migration INSERT trigger keeps FTS5 in sync.
        let inserted_id = store
            .insert_message(
                NODE,
                &msg(
                    ThreadId::Contact(peer.into()),
                    Direction::In,
                    Some("Nova"),
                    "fresh telemetry packet",
                    10,
                ),
            )
            .unwrap()
            .unwrap();
        assert_eq!(store.search(NODE, "telemetry", 10).unwrap().len(), 1);
        assert_eq!(store.search(NODE, "Nova", 10).unwrap().len(), 1);

        // Post-migration UPDATE trigger removes old terms and indexes new terms.
        let fts_match_count = |term: &str| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                params![term],
                |r| r.get(0),
            )
            .unwrap()
        };
        conn.execute(
            "UPDATE messages SET sender = 'Orion', text = 'revised solar reading' WHERE id = ?1",
            params![inserted_id],
        )
        .unwrap();
        assert!(store.search(NODE, "telemetry", 10).unwrap().is_empty());
        assert!(store.search(NODE, "Nova", 10).unwrap().is_empty());
        assert_eq!(fts_match_count("\"telemetry\""), 0);
        assert_eq!(fts_match_count("\"Nova\""), 0);
        assert_eq!(store.search(NODE, "solar", 10).unwrap().len(), 1);
        assert_eq!(store.search(NODE, "Orion", 10).unwrap().len(), 1);
        assert_eq!(fts_match_count("\"solar\""), 1);
        assert_eq!(fts_match_count("\"Orion\""), 1);

        // Post-migration DELETE trigger removes deleted row from FTS5.
        conn.execute("DELETE FROM messages WHERE id = ?1", params![inserted_id])
            .unwrap();
        assert!(store.search(NODE, "solar", 10).unwrap().is_empty());
        assert!(store.search(NODE, "Orion", 10).unwrap().is_empty());
        assert_eq!(fts_match_count("\"solar\""), 0);
        assert_eq!(fts_match_count("\"Orion\""), 0);

        // Warm reopen skips write DDL and succeeds even while another connection
        // holds an active BEGIN IMMEDIATE write lock.
        let mut locker = Connection::open(&path).unwrap();
        let tx = locker
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let warm = Store::open(&path);
        assert!(
            warm.is_ok(),
            "warm Store::open attempted a write lock / DDL: {:?}",
            warm.err()
        );
        let warm = warm.unwrap();
        assert_eq!(warm.search(NODE, "beacon", 10).unwrap().len(), 1);
        drop(tx);
    }

    #[test]
    fn fts_trigram_search_matches_like_parity_on_all_edge_cases() {
        let s = Store::open_memory().unwrap();
        let visible_ch = Channel {
            idx: 0,
            name: "#visible".into(),
            secret: [0x11; 16],
        };
        let removed_ch = Channel {
            idx: 1,
            name: "#removed".into(),
            secret: [0x22; 16],
        };
        s.replace_channels(NODE, &[visible_ch.clone(), removed_ch])
            .unwrap();

        let dm = ThreadId::Contact("a1b2c3d4e5f6".into());
        let rows = [
            (ThreadId::Channel(0), Some("Dave"), "Antenna signal", 1),
            (ThreadId::Channel(0), Some("Al"), "50% off sale", 2),
            (ThreadId::Channel(0), Some("Al"), "500 off sale", 3),
            (ThreadId::Channel(0), Some("Al"), "a_b_c token", 4),
            (ThreadId::Channel(0), Some("Al"), "axbxc token", 5),
            (ThreadId::Channel(0), Some("Al"), r"path C:\temp\log", 6),
            (ThreadId::Channel(0), Some("Al"), "path C:templog", 7),
            (ThreadId::Channel(0), Some("Al"), r#"say "hello" now"#, 8),
            (ThreadId::Channel(0), Some("Al"), "äbc lowercase umlaut", 9),
            (ThreadId::Channel(0), Some("Al"), "Äbc uppercase umlaut", 10),
            (dm.clone(), None, "abc\0def nul payload", 11),
            (dm.clone(), None, "abc\0xyz other nul", 12),
            (
                ThreadId::Channel(1),
                Some("Ghost"),
                "hidden Antenna secret",
                13,
            ),
        ];

        for (thread, sender, body, ts) in rows {
            s.insert_message(NODE, &msg(thread, Direction::In, sender, body, ts))
                .unwrap();
        }

        // Remove slot 1 so its rows become hidden.
        s.replace_channels(NODE, &[visible_ch]).unwrap();

        let search_texts = |q: &str| -> Vec<String> {
            let direct: Vec<String> = s
                .search(NODE, q, 100)
                .unwrap()
                .into_iter()
                .map(|m| m.text)
                .collect();
            let snap = s.search_snapshot(NODE, q, 100).unwrap();
            let snap_texts: Vec<String> = snap.hits.into_iter().map(|h| h.message.text).collect();
            assert_eq!(
                direct, snap_texts,
                "search vs search_snapshot mismatch for {q:?}"
            );
            direct
        };

        // Empty and whitespace-only.
        assert!(search_texts("").is_empty());
        assert!(search_texts("   \t\n").is_empty());
        assert_eq!(
            s.search_snapshot(NODE, "   ", 10).unwrap().channels.len(),
            1
        );

        // 1-char and 2-char queries (indexed LIKE path).
        assert_eq!(search_texts("%"), vec!["50% off sale"]);
        assert_eq!(search_texts("_"), vec!["a_b_c token"]);
        assert_eq!(search_texts(r"\"), vec![r"path C:\temp\log"]);
        assert_eq!(search_texts("50%"), vec!["50% off sale"]);
        assert_eq!(search_texts("a_b"), vec!["a_b_c token"]);
        assert_eq!(search_texts(r"\temp"), vec![r"path C:\temp\log"]);
        assert_eq!(search_texts("da"), vec!["Antenna signal"]);

        // 3+-char ASCII case-insensitive match, excluding hidden channel rows.
        assert_eq!(search_texts("ANTENNA"), vec!["Antenna signal"]);
        assert_eq!(search_texts("dAvE"), vec!["Antenna signal"]);
        assert!(search_texts("Ghost").is_empty());

        // Embedded quotes in FTS5 phrase query.
        assert_eq!(search_texts(r#""hel"#), vec![r#"say "hello" now"#]);
        assert_eq!(search_texts(r#"llo" n"#), vec![r#"say "hello" now"#]);

        // Unicode case-folding mismatch: LIKE post-filter MUST reject "Äbc" for "äbc".
        assert_eq!(search_texts("äbc"), vec!["äbc lowercase umlaut"]);
        assert_eq!(search_texts("Äbc"), vec!["Äbc uppercase umlaut"]);

        // Embedded NUL falls back to LIKE and preserves exact SQLite LIKE
        // semantics (SQLite LIKE terminates pattern/haystack at NUL, so both
        // "abc\0..." rows match "%abc\0def%").
        assert_eq!(
            search_texts("abc\0def"),
            vec!["abc\0xyz other nul", "abc\0def nul payload"]
        );
    }

    #[test]
    fn messages_page_and_messages_since_contracts() {
        let s = Store::open_memory().unwrap();
        let dm = ThreadId::Contact("a1a1a1a1a1a1".into());

        // Matrix for 0 stored rows x limits 0, 1, 2.
        for limit in [0u32, 1, 2] {
            let page = s.messages_page(NODE, &dm, limit).unwrap();
            assert!(page.messages.is_empty());
            assert!(!page.has_older);
        }
        assert!(s.messages_since(NODE, &dm, 0).unwrap().is_empty());

        // 1 stored row x limits 0, 1, 2.
        let m1 = s
            .insert_message(NODE, &msg(dm.clone(), Direction::In, None, "one", 1))
            .unwrap()
            .unwrap();
        let p1_0 = s.messages_page(NODE, &dm, 0).unwrap();
        assert!(p1_0.messages.is_empty());
        assert!(p1_0.has_older);

        let p1_1 = s.messages_page(NODE, &dm, 1).unwrap();
        assert_eq!(p1_1.messages.len(), 1);
        assert_eq!(p1_1.messages[0].id, m1);
        assert!(!p1_1.has_older);

        let p1_2 = s.messages_page(NODE, &dm, 2).unwrap();
        assert_eq!(p1_2.messages.len(), 1);
        assert_eq!(p1_2.messages[0].id, m1);
        assert!(!p1_2.has_older);

        // 2 stored rows x limits 0, 1, 2.
        let m2 = s
            .insert_message(NODE, &msg(dm.clone(), Direction::In, None, "two", 2))
            .unwrap()
            .unwrap();
        let p2_0 = s.messages_page(NODE, &dm, 0).unwrap();
        assert!(p2_0.messages.is_empty());
        assert!(p2_0.has_older);

        let p2_1 = s.messages_page(NODE, &dm, 1).unwrap();
        assert_eq!(p2_1.messages.len(), 1);
        assert_eq!(p2_1.messages[0].id, m2);
        assert!(p2_1.has_older);

        let p2_2 = s.messages_page(NODE, &dm, 2).unwrap();
        assert_eq!(
            p2_2.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m1, m2]
        );
        assert!(!p2_2.has_older);

        // Empty node and empty contact key return empty page / empty since.
        assert_eq!(
            s.messages_page("", &dm, 10).unwrap(),
            MessagePage {
                messages: Vec::new(),
                has_older: false,
            }
        );
        assert_eq!(
            s.messages_page(NODE, &ThreadId::Contact(String::new()), 10)
                .unwrap(),
            MessagePage {
                messages: Vec::new(),
                has_older: false,
            }
        );
        assert!(s.messages_since("", &dm, 0).unwrap().is_empty());
        assert!(
            s.messages_since(NODE, &ThreadId::Contact(String::new()), 0)
                .unwrap()
                .is_empty()
        );

        // Higher duplicate-secret channel slot is unaddressable.
        s.replace_channels(
            NODE,
            &[
                Channel {
                    idx: 1,
                    name: "#low".into(),
                    secret: [9; 16],
                },
                Channel {
                    idx: 5,
                    name: "#high".into(),
                    secret: [9; 16],
                },
            ],
        )
        .unwrap();
        let c1 = s
            .insert_message(
                NODE,
                &msg(ThreadId::Channel(1), Direction::In, Some("Al"), "c1", 10),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            s.messages_page(NODE, &ThreadId::Channel(1), 10)
                .unwrap()
                .messages
                .len(),
            1
        );
        assert_eq!(
            s.messages_page(NODE, &ThreadId::Channel(5), 10).unwrap(),
            MessagePage {
                messages: Vec::new(),
                has_older: false,
            }
        );
        assert!(
            s.messages_since(NODE, &ThreadId::Channel(5), 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            s.messages_since(NODE, &ThreadId::Channel(1), 0)
                .unwrap()
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec![c1]
        );

        // messages_since: partial, all, none, and competing node isolation.
        let m3 = s
            .insert_message(NODE, &msg(dm.clone(), Direction::In, None, "three", 3))
            .unwrap()
            .unwrap();
        s.insert_message(OTHER, &msg(dm.clone(), Direction::In, None, "other", 4))
            .unwrap();

        assert_eq!(
            s.messages_since(NODE, &dm, 0)
                .unwrap()
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec![m1, m2, m3]
        );
        assert_eq!(
            s.messages_since(NODE, &dm, m1)
                .unwrap()
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec![m2, m3]
        );
        assert!(s.messages_since(NODE, &dm, m3).unwrap().is_empty());
    }

    #[test]
    fn insert_messages_batch_and_commit_snapshot_atomicity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("batch_atomic.db");
        let s = Store::open(&path).unwrap();

        // Empty batch is a no-op and does not bump revisions.
        let r0 = s.revisions();
        assert!(s.insert_messages_batch(NODE, &[]).unwrap().is_empty());
        assert_eq!(s.revisions(), r0);

        let dm = ThreadId::Contact("c0ffee123456".into());
        let pre = msg(dm.clone(), Direction::In, None, "pre-existing", 1);
        let pre_id = s.insert_message(NODE, &pre).unwrap().unwrap();

        let m_a = msg(dm.clone(), Direction::In, None, "alpha", 2);
        let m_b = msg(dm.clone(), Direction::In, None, "beta", 3);
        // Includes pre-existing duplicate and in-batch duplicate.
        let ids = s
            .insert_messages_batch(NODE, &[pre.clone(), m_a.clone(), m_a.clone(), m_b.clone()])
            .unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids[0] > pre_id && ids[1] > ids[0]);
        assert_eq!(s.message(NODE, ids[0]).unwrap().unwrap().text, "alpha");
        assert_eq!(s.message(NODE, ids[1]).unwrap().unwrap().text, "beta");

        // All-duplicate batch returns empty and does not bump revisions.
        let r_after = s.revisions();
        assert!(
            s.insert_messages_batch(NODE, &[m_a, m_b])
                .unwrap()
                .is_empty()
        );
        assert_eq!(s.revisions(), r_after);

        // commit_snapshot writes device + last_node + channels + contacts atomically.
        let dev1 = device(NODE, "Before");
        let ch1 = vec![Channel {
            idx: 0,
            name: "#orig".into(),
            secret: [1; 16],
        }];
        let contacts1 = vec![make_contact("111111111111", 'a', "OrigContact")];
        s.commit_snapshot(&dev1, &ch1, &contacts1).unwrap();
        assert_eq!(s.device(NODE).unwrap(), Some(dev1.clone()));
        assert_eq!(s.last_node().unwrap().as_deref(), Some(NODE));
        assert_eq!(s.channels(NODE).unwrap(), ch1);
        assert_eq!(s.contacts(NODE).unwrap(), contacts1);

        // Trigger a failure on contact insert; entire commit_snapshot must roll back.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER abort_bad_contact BEFORE INSERT ON contacts \
             WHEN NEW.name = 'FAIL' BEGIN SELECT RAISE(ABORT, 'fail'); END;",
        )
        .unwrap();

        let rev_before_fail = s.revisions();
        let dev2 = device(NODE, "AfterFail");
        let ch2 = vec![Channel {
            idx: 0,
            name: "#new".into(),
            secret: [2; 16],
        }];
        let contacts2 = vec![
            make_contact("222222222222", 'b', "Good"),
            make_contact("333333333333", 'c', "FAIL"),
        ];
        assert!(s.commit_snapshot(&dev2, &ch2, &contacts2).is_err());
        assert_eq!(s.device(NODE).unwrap(), Some(dev1));
        assert_eq!(s.channels(NODE).unwrap(), ch1);
        assert_eq!(s.contacts(NODE).unwrap(), contacts1);
        assert_eq!(s.revisions(), rev_before_fail);
    }

    #[test]
    fn revisions_domain_isolation() {
        let s = Store::open_memory().unwrap();
        let cloned = s.clone();
        assert_eq!(s.revisions(), StoreRevisionsSnapshot::default());

        // save_device -> device + overall only.
        let r0 = s.revisions();
        s.save_device(&device(NODE, "N1")).unwrap();
        let r1 = cloned.revisions();
        assert_eq!(r1.device, r0.device + 1);
        assert_eq!(r1.overall, r0.overall + 1);
        assert_eq!(r1.threads, r0.threads);
        assert_eq!(r1.channels, r0.channels);
        assert_eq!(r1.contacts, r0.contacts);
        assert_eq!(r1.message_inserts, r0.message_inserts);
        assert_eq!(r1.message_statuses, r0.message_statuses);

        // upsert_contacts -> contacts + threads + overall only.
        let c = make_contact("aabbccddeeff", '0', "Bob");
        s.upsert_contacts(NODE, std::slice::from_ref(&c)).unwrap();
        let r2 = s.revisions();
        assert_eq!(r2.contacts, r1.contacts + 1);
        assert_eq!(r2.threads, r1.threads + 1);
        assert_eq!(r2.overall, r1.overall + 1);
        assert_eq!(r2.device, r1.device);
        assert_eq!(r2.channels, r1.channels);
        assert_eq!(r2.message_inserts, r1.message_inserts);
        assert_eq!(r2.message_statuses, r1.message_statuses);

        // replace_channels -> channels + threads + overall only.
        s.replace_channels(
            NODE,
            &[Channel {
                idx: 0,
                name: "#pub".into(),
                secret: [1; 16],
            }],
        )
        .unwrap();
        let r3 = s.revisions();
        assert_eq!(r3.channels, r2.channels + 1);
        assert_eq!(r3.threads, r2.threads + 1);
        assert_eq!(r3.overall, r2.overall + 1);
        assert_eq!(r3.contacts, r2.contacts);
        assert_eq!(r3.message_inserts, r2.message_inserts);
        assert_eq!(r3.message_statuses, r2.message_statuses);

        // insert_message (new) -> message_inserts + threads + overall (NOT message_statuses).
        let dm = ThreadId::Contact("aabbccddeeff".into());
        let out_row = NewMessage {
            thread: dm.clone(),
            direction: Direction::Out,
            sender: None,
            text: "hi".into(),
            sender_ts: 10,
            received_at: 10,
            path_len: None,
            snr: None,
            status: DeliveryStatus::Pending,
        };
        let id = s.insert_message(NODE, &out_row).unwrap().unwrap();
        let r4 = s.revisions();
        assert_eq!(r4.message_inserts, r3.message_inserts + 1);
        assert_eq!(r4.threads, r3.threads + 1);
        assert_eq!(r4.overall, r3.overall + 1);
        assert_eq!(r4.message_statuses, r3.message_statuses);

        // Duplicate insert -> bumps nothing.
        assert_eq!(s.insert_message(NODE, &out_row).unwrap(), None);
        assert_eq!(s.revisions(), r4);

        // set_status (existing row) -> message_statuses + threads + overall (NOT message_inserts).
        s.set_status(id, DeliveryStatus::Sent, Some([1, 2, 3, 4]))
            .unwrap();
        let r5 = s.revisions();
        assert_eq!(r5.message_statuses, r4.message_statuses + 1);
        assert_eq!(r5.threads, r4.threads + 1);
        assert_eq!(r5.overall, r4.overall + 1);
        assert_eq!(r5.message_inserts, r4.message_inserts);

        // set_status (missing row) -> bumps nothing.
        s.set_status(999_999, DeliveryStatus::Failed, None).unwrap();
        assert_eq!(s.revisions(), r5);

        // fail_unfinished -> bumps message_statuses when changed > 0, nothing when 0.
        assert_eq!(s.fail_unfinished(NODE).unwrap(), 1);
        let r6 = s.revisions();
        assert_eq!(r6.message_statuses, r5.message_statuses + 1);
        assert_eq!(r6.threads, r5.threads + 1);
        assert_eq!(r6.overall, r5.overall + 1);
        assert_eq!(r6.message_inserts, r5.message_inserts);

        assert_eq!(s.fail_unfinished(NODE).unwrap(), 0);
        assert_eq!(s.revisions(), r6);

        // mark_read -> threads + overall only.
        s.mark_read(NODE, &dm).unwrap();
        let r7 = s.revisions();
        assert_eq!(r7.threads, r6.threads + 1);
        assert_eq!(r7.overall, r6.overall + 1);
        assert_eq!(r7.message_inserts, r6.message_inserts);
        assert_eq!(r7.message_statuses, r6.message_statuses);
        assert_eq!(r7.channels, r6.channels);
        assert_eq!(r7.contacts, r6.contacts);
        assert_eq!(r7.device, r6.device);

        // commit_snapshot -> device + channels + contacts + threads + overall.
        s.commit_snapshot(&device(NODE, "N2"), &[], &[c]).unwrap();
        let r8 = s.revisions();
        assert_eq!(r8.device, r7.device + 1);
        assert_eq!(r8.channels, r7.channels + 1);
        assert_eq!(r8.contacts, r7.contacts + 1);
        assert_eq!(r8.threads, r7.threads + 1);
        assert_eq!(r8.overall, r7.overall + 1);
        assert_eq!(r8.message_inserts, r7.message_inserts);
        assert_eq!(r8.message_statuses, r7.message_statuses);
    }

    #[test]
    fn perf_bench_example_builds_and_runs_cleanly() {
        let output = Command::new(env!("CARGO"))
            .args([
                "run",
                "--quiet",
                "-p",
                "hedgerow-core",
                "--example",
                "perf_bench",
            ])
            .output()
            .expect("failed to invoke cargo run for perf_bench");

        assert!(
            output.status.success(),
            "perf_bench failed (status {:?}):\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let parsed: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("perf_bench stdout is not valid JSON");
        for key in [
            "baseline_snapshot_ms",
            "optimized_snapshot_ms",
            "snapshot_reduction_pct",
            "baseline_search_3plus_ms",
            "optimized_search_3plus_ms",
            "search_3plus_reduction_pct",
            "messages_page_ms",
            "messages_since_ms",
            "commit_snapshot_ms",
        ] {
            assert!(
                parsed
                    .get(key)
                    .and_then(serde_json::Value::as_f64)
                    .is_some(),
                "missing numeric JSON key {key} in {parsed}"
            );
        }
    }
}
