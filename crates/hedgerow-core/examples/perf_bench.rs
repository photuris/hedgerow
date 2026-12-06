//! Synthetic side-by-side performance benchmark comparing legacy baseline SQL
//! against the optimized `hedgerow-core` `Store` APIs on a pinned 10,000-message
//! on-disk SQLite workload.
//!
//! Uses only a temporary SQLite database and never touches radio hardware.

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use hedgerow_core::model::{
    Channel, Contact, ContactKind, DeliveryStatus, DeviceInfo, Direction, NewMessage, ThreadId,
};
use hedgerow_core::store::Store;
use hedgerow_core::text;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

const NODE: &str = "aa00000000000000000000000000000000000000000000000000000000000000";
const SCRATCH_NODE: &str = "bb00000000000000000000000000000000000000000000000000000000000000";
const WARMUP_REPS: usize = 3;
const MEASURED_REPS: usize = 30;

const LEGACY_SEARCH_SQL: &str = "SELECT id, direction, sender, text, sender_ts, received_at, \
     path_len, snr, status, thread_kind, thread_key \
     FROM messages \
     WHERE node_id = ?1 \
       AND (thread_kind != 'channel' \
            OR thread_key LIKE 'idx:%' \
            OR thread_key IN (SELECT secret_hex FROM channels WHERE node_id = ?1)) \
       AND (text LIKE ?2 ESCAPE '\\' OR sender LIKE ?2 ESCAPE '\\') \
     ORDER BY id DESC";

fn make_device(node_id: &str) -> DeviceInfo {
    DeviceInfo {
        node_id: node_id.to_string(),
        name: "BenchNode".to_string(),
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
        firmware: Some("1.3.6".to_string()),
        fw_build: Some("bench".to_string()),
        model: Some("Synthetic".to_string()),
        max_contacts: Some(255),
        max_channels: Some(8),
        battery_mv: Some(4100),
    }
}

fn make_channels() -> Vec<Channel> {
    (0u8..5)
        .map(|idx| Channel {
            idx,
            name: format!("#chan-{idx}"),
            secret: [idx + 1; 16],
        })
        .collect()
}

fn make_contacts() -> Vec<Contact> {
    (0u32..200)
        .map(|i| Contact {
            public_key: format!("{i:012x}{:052x}", 0u8),
            name: format!("Contact {i:03}"),
            kind: ContactKind::Chat,
            path_len: 1,
            last_advert: 1_700_000_000 + i,
            lat: 0,
            lon: 0,
            last_modified: 1_700_000_000 + i,
        })
        .collect()
}

fn make_message(thread: ThreadId, sender: Option<String>, idx: usize, ts: u32) -> NewMessage {
    let text = if idx.is_multiple_of(50) {
        format!("repeater relay check #{idx} on ridge")
    } else {
        format!("signal check #{idx} hop status nominal")
    };

    NewMessage {
        thread,
        direction: Direction::In,
        sender,
        text,
        sender_ts: ts,
        received_at: i64::from(ts),
        path_len: Some(2),
        snr: Some(7.5),
        status: DeliveryStatus::Received,
    }
}

fn seed_workload(
    store: &Store,
    device: &DeviceInfo,
    channels: &[Channel],
    contacts: &[Contact],
) -> Result<i64, Box<dyn std::error::Error>> {
    store.commit_snapshot(device, channels, contacts)?;

    let mut read_batch = Vec::with_capacity(9_850);
    let mut unread_batch = Vec::with_capacity(150);
    let mut global_idx = 0usize;
    let mut ts = 1_700_000_000u32;

    // 5 channels x 1,000 messages each = 5,000 messages (all read).
    for ch in 0u8..5 {
        for m in 0..1_000 {
            let sender = Some(format!("Node{:02}", m % 20));
            read_batch.push(make_message(ThreadId::Channel(ch), sender, global_idx, ts));
            global_idx += 1;
            ts += 1;
        }
    }

    // 15 DMs: 5 with 334 messages + 10 with 333 messages = 5,000 messages.
    // Newest 10 incoming messages per DM remain unread (150 total unread).
    for (dm_idx, contact) in contacts.iter().take(15).enumerate() {
        let total_for_dm = if dm_idx < 5 { 334 } else { 333 };
        let read_for_dm = total_for_dm - 10;
        let thread = ThreadId::Contact(contact.prefix());

        for _ in 0..read_for_dm {
            read_batch.push(make_message(thread.clone(), None, global_idx, ts));
            global_idx += 1;
            ts += 1;
        }
    }

    let inserted_read = store.insert_messages_batch(NODE, &read_batch)?;

    for ch in 0u8..5 {
        store.mark_read(NODE, &ThreadId::Channel(ch))?;
    }
    for contact in contacts.iter().take(15) {
        store.mark_read(NODE, &ThreadId::Contact(contact.prefix()))?;
    }

    for contact in contacts.iter().take(15) {
        let thread = ThreadId::Contact(contact.prefix());
        for _ in 0..10 {
            unread_batch.push(make_message(thread.clone(), None, global_idx, ts));
            global_idx += 1;
            ts += 1;
        }
    }

    let inserted_unread = store.insert_messages_batch(NODE, &unread_batch)?;

    assert_eq!(global_idx, 10_000);
    assert_eq!(inserted_read.len() + inserted_unread.len(), 10_000);

    let snap = store.snapshot(NODE)?;
    assert_eq!(snap.threads.len(), 20);
    assert_eq!(snap.unread_total, 150);

    // Return the 5th-newest id in channel 0 so messages_since reads 4 rows.
    let ch0_recent = store.messages(NODE, &ThreadId::Channel(0), 5)?;
    let after_id = ch0_recent
        .first()
        .map(|m| m.id)
        .ok_or("channel 0 unexpectedly empty")?;

    Ok(after_id)
}

fn legacy_snapshot(conn: &mut Connection, node: &str) -> Result<(usize, u32), rusqlite::Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;

    let channels: Vec<(u8, String, String)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT idx, name, secret_hex FROM channels WHERE node_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let _device: Option<String> = {
        let mut stmt = tx.prepare_cached("SELECT info_json FROM devices WHERE node_id = ?1")?;
        stmt.query_row(params![node], |r| r.get(0)).optional()?
    };

    let _states: HashMap<(String, String), (i64, String, i64)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT thread_kind, thread_key, last_read_id, notify, archived_id \
             FROM thread_state WHERE node_id = ?1",
        )?;
        let rows = stmt.query_map(params![node], |r| {
            Ok(((r.get(0)?, r.get(1)?), (r.get(2)?, r.get(3)?, r.get(4)?)))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let _contacts: Vec<(String, String)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT public_key, name FROM contacts WHERE node_id = ?1 ORDER BY public_key",
        )?;
        let rows = stmt.query_map(params![node], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    type LatestEntry = (i64, Option<String>, String, i64);
    let latest: HashMap<(String, String), LatestEntry> = {
        let mut stmt = tx.prepare_cached(
            "SELECT m.thread_kind, m.thread_key, m.id, m.sender, m.text, m.received_at \
             FROM messages m \
             JOIN ( \
               SELECT thread_kind, thread_key, max(id) AS max_id \
               FROM messages \
               WHERE node_id = ?1 \
               GROUP BY thread_kind, thread_key \
             ) latest ON m.id = latest.max_id",
        )?;
        let rows = stmt.query_map(params![node], |r| {
            Ok((
                (r.get(0)?, r.get(1)?),
                (r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?),
            ))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let _unreads: HashMap<(String, String), u32> = {
        let mut stmt = tx.prepare_cached(
            "SELECT m.thread_kind, m.thread_key, count(*) \
             FROM messages m \
             LEFT JOIN thread_state s \
               ON s.node_id = m.node_id AND s.thread_kind = m.thread_kind \
               AND s.thread_key = m.thread_key \
             WHERE m.node_id = ?1 AND m.direction = 'in' \
               AND m.id > coalesce(s.last_read_id, 0) \
             GROUP BY m.thread_kind, m.thread_key",
        )?;
        let rows = stmt.query_map(params![node], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let unread_total: u32 = {
        let mut stmt = tx.prepare_cached(
            "SELECT count(*) \
             FROM messages m \
             LEFT JOIN thread_state s \
               ON s.node_id = m.node_id AND s.thread_kind = m.thread_kind \
               AND s.thread_key = m.thread_key \
             WHERE m.node_id = ?1 AND m.direction = 'in' \
               AND m.id > coalesce(s.last_read_id, 0) \
               AND (m.thread_kind = 'contact' \
                    OR m.thread_key IN (SELECT secret_hex FROM channels WHERE node_id = ?1))",
        )?;
        stmt.query_row(params![node], |r| r.get(0))?
    };

    tx.commit()?;

    let contact_count = latest.keys().filter(|(k, _)| k == "contact").count();

    Ok((channels.len() + contact_count, unread_total))
}

fn legacy_search(
    conn: &mut Connection,
    node: &str,
    query: &str,
    limit: usize,
) -> Result<usize, rusqlite::Error> {
    let pattern = format!("%{query}%");
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let _channels: Vec<(u8, String, String)> = {
        let mut stmt = tx.prepare_cached(
            "SELECT idx, name, secret_hex FROM channels WHERE node_id = ?1 ORDER BY idx",
        )?;
        let rows = stmt.query_map(params![node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut found = 0usize;

    {
        let mut stmt = tx.prepare_cached(LEGACY_SEARCH_SQL)?;
        let mut rows = stmt.query(params![node, pattern])?;

        while found < limit
            && let Some(r) = rows.next()?
        {
            let _id: i64 = r.get(0)?;
            let _direction: String = r.get(1)?;
            let _sender: Option<String> = r.get(2)?;
            let _text: String = r.get(3)?;
            let _sender_ts: u32 = r.get(4)?;
            let _received_at: i64 = r.get(5)?;
            let _path_len: Option<u8> = r.get(6)?;
            let _snr: Option<f64> = r.get(7)?;
            let _status: String = r.get(8)?;
            let _kind: String = r.get(9)?;
            let _key: String = r.get(10)?;
            found += 1;
        }
    }

    tx.commit()?;

    Ok(found)
}

fn compute_median(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);

    let mid = samples.len() / 2;
    if samples.len().is_multiple_of(2) {
        (samples[mid - 1] + samples[mid]) / 2.0
    } else {
        samples[mid]
    }
}

fn median_ms<E>(mut f: impl FnMut(usize) -> Result<(), E>) -> Result<f64, E> {
    for i in 0..WARMUP_REPS {
        f(i)?;
    }

    let mut samples = Vec::with_capacity(MEASURED_REPS);

    for i in 0..MEASURED_REPS {
        let started = Instant::now();
        f(WARMUP_REPS + i)?;
        samples.push(started.elapsed().as_secs_f64() * 1_000.0);
    }

    Ok(compute_median(&mut samples))
}

fn reduction_pct(baseline: f64, optimized: f64) -> f64 {
    if baseline <= 0.0 {
        0.0
    } else {
        (baseline - optimized) / baseline * 100.0
    }
}

fn round3(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("perf_bench.db");
    let store = Store::open(&db_path)?;
    let device = make_device(NODE);
    let channels = make_channels();
    let contacts = make_contacts();
    let after_id = seed_workload(&store, &device, &channels, &contacts)?;

    // Dedicated read-only connection on the same file for legacy SQL baselines.
    let mut legacy_conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    legacy_conn.pragma_update(None, "temp_store", "MEMORY")?;
    legacy_conn.pragma_update(None, "cache_size", -16_000)?;
    legacy_conn.pragma_update(None, "mmap_size", 67_108_864)?;

    // 1. Snapshot (threads + channels + device + unread_total).
    let baseline_snapshot_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let (threads, unread) = legacy_snapshot(&mut legacy_conn, NODE)?;
        assert_eq!(threads, 20);
        assert_eq!(unread, 150);
        black_box((threads, unread));
        Ok(())
    })?;
    let optimized_snapshot_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let snap = store.snapshot(NODE)?;
        assert_eq!(snap.threads.len(), 20);
        assert_eq!(snap.unread_total, 150);
        black_box(snap);
        Ok(())
    })?;

    // 2. Search >= 3 chars ("repeater", ~2% match rate = 200 hits).
    let baseline_search_3plus_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let hits = legacy_search(&mut legacy_conn, NODE, "repeater", 200)?;
        assert_eq!(hits, 200);
        black_box(hits);
        Ok(())
    })?;
    let optimized_search_3plus_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let hits = store.search(NODE, "repeater", 200)?;
        assert_eq!(hits.len(), 200);
        black_box(hits);
        Ok(())
    })?;

    // 3. Search 2 chars ("re", limit 200).
    let baseline_search_2char_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let hits = legacy_search(&mut legacy_conn, NODE, "re", 200)?;
        assert_eq!(hits, 200);
        black_box(hits);
        Ok(())
    })?;
    let optimized_search_2char_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let hits = store.search(NODE, "re", 200)?;
        assert_eq!(hits.len(), 200);
        black_box(hits);
        Ok(())
    })?;

    // 4. Messages page (50 rows + has_older).
    let ch0 = ThreadId::Channel(0);
    let baseline_messages_page_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let msgs = store.messages(NODE, &ch0, 50)?;
        let oldest = msgs.first().map_or(0, |m| m.id);
        let has_older = store.has_older_messages(NODE, &ch0, oldest)?;
        assert_eq!(msgs.len(), 50);
        assert!(has_older);
        black_box((msgs, has_older));
        Ok(())
    })?;
    let optimized_messages_page_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let page = store.messages_page(NODE, &ch0, 50)?;
        assert_eq!(page.messages.len(), 50);
        assert!(page.has_older);
        black_box(page);
        Ok(())
    })?;

    // 5. Incremental messages_since (4 new rows vs full 50-row page reload).
    let baseline_messages_since_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let msgs = store.messages(NODE, &ch0, 50)?;
        assert_eq!(msgs.len(), 50);
        black_box(msgs);
        Ok(())
    })?;
    let optimized_messages_since_ms = median_ms(|_| -> Result<(), Box<dyn std::error::Error>> {
        let msgs = store.messages_since(NODE, &ch0, after_id)?;
        assert_eq!(msgs.len(), 4);
        black_box(msgs);
        Ok(())
    })?;

    // 6. Connect snapshot commit (device + 5 channels + 200 contacts).
    // Interleave baseline and optimized repetitions so both observe identical
    // WAL allocation state and CPU frequency.
    for _ in 0..WARMUP_REPS {
        store.save_device(&device)?;
        store.replace_channels(NODE, &channels)?;
        store.replace_contacts(NODE, &contacts)?;
        store.commit_snapshot(&device, &channels, &contacts)?;
    }
    let mut base_commit_samples = Vec::with_capacity(MEASURED_REPS);
    let mut opt_commit_samples = Vec::with_capacity(MEASURED_REPS);
    for _ in 0..MEASURED_REPS {
        let t0 = Instant::now();
        store.save_device(&device)?;
        store.replace_channels(NODE, &channels)?;
        store.replace_contacts(NODE, &contacts)?;
        base_commit_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);

        let t1 = Instant::now();
        store.commit_snapshot(&device, &channels, &contacts)?;
        opt_commit_samples.push(t1.elapsed().as_secs_f64() * 1_000.0);
    }
    let baseline_commit_snapshot_ms = compute_median(&mut base_commit_samples);
    let optimized_commit_snapshot_ms = compute_median(&mut opt_commit_samples);

    // 7. Batch insert (50 new messages on scratch node).
    let scratch_channel = Channel {
        idx: 0,
        name: "#scratch".into(),
        secret: text::PUBLIC_CHANNEL_SECRET,
    };
    store.replace_channels(SCRATCH_NODE, &[scratch_channel])?;

    let baseline_insert_messages_batch_ms =
        median_ms(|rep| -> Result<(), Box<dyn std::error::Error>> {
            let base_ts = 1_800_000_000u32 + u32::try_from(rep * 100).unwrap_or(0);
            for i in 0u32..50 {
                let row = NewMessage {
                    thread: ThreadId::Channel(0),
                    direction: Direction::In,
                    sender: Some("Batch".into()),
                    text: format!("baseline batch msg {rep}-{i}"),
                    sender_ts: base_ts + i,
                    received_at: i64::from(base_ts + i),
                    path_len: None,
                    snr: None,
                    status: DeliveryStatus::Received,
                };
                let id = store.insert_message(SCRATCH_NODE, &row)?;
                assert!(id.is_some());
            }
            Ok(())
        })?;
    let optimized_insert_messages_batch_ms =
        median_ms(|rep| -> Result<(), Box<dyn std::error::Error>> {
            let base_ts = 1_900_000_000u32 + u32::try_from(rep * 100).unwrap_or(0);
            let batch: Vec<NewMessage> = (0u32..50)
                .map(|i| NewMessage {
                    thread: ThreadId::Channel(0),
                    direction: Direction::In,
                    sender: Some("Batch".into()),
                    text: format!("optimized batch msg {rep}-{i}"),
                    sender_ts: base_ts + i,
                    received_at: i64::from(base_ts + i),
                    path_len: None,
                    snr: None,
                    status: DeliveryStatus::Received,
                })
                .collect();
            let ids = store.insert_messages_batch(SCRATCH_NODE, &batch)?;
            assert_eq!(ids.len(), 50);
            Ok(())
        })?;

    let snapshot_reduction_pct = reduction_pct(baseline_snapshot_ms, optimized_snapshot_ms);
    let search_3plus_reduction_pct =
        reduction_pct(baseline_search_3plus_ms, optimized_search_3plus_ms);
    let search_2char_reduction_pct =
        reduction_pct(baseline_search_2char_ms, optimized_search_2char_ms);
    let messages_page_reduction_pct =
        reduction_pct(baseline_messages_page_ms, optimized_messages_page_ms);
    let messages_since_reduction_pct =
        reduction_pct(baseline_messages_since_ms, optimized_messages_since_ms);
    let commit_snapshot_reduction_pct =
        reduction_pct(baseline_commit_snapshot_ms, optimized_commit_snapshot_ms);
    let insert_messages_batch_reduction_pct = reduction_pct(
        baseline_insert_messages_batch_ms,
        optimized_insert_messages_batch_ms,
    );

    let report = json!({
        "workload": {
            "messages": 10_000,
            "threads": 20,
            "channels": 5,
            "dms": 15,
            "contacts": 200,
            "unread": 150,
            "measured_reps": MEASURED_REPS,
        },
        "baseline_snapshot_ms": round3(baseline_snapshot_ms),
        "optimized_snapshot_ms": round3(optimized_snapshot_ms),
        "snapshot_reduction_pct": round3(snapshot_reduction_pct),
        "baseline_search_3plus_ms": round3(baseline_search_3plus_ms),
        "optimized_search_3plus_ms": round3(optimized_search_3plus_ms),
        "search_3plus_reduction_pct": round3(search_3plus_reduction_pct),
        "baseline_search_2char_ms": round3(baseline_search_2char_ms),
        "optimized_search_2char_ms": round3(optimized_search_2char_ms),
        "search_2char_reduction_pct": round3(search_2char_reduction_pct),
        "baseline_messages_page_ms": round3(baseline_messages_page_ms),
        "optimized_messages_page_ms": round3(optimized_messages_page_ms),
        "messages_page_ms": round3(optimized_messages_page_ms),
        "messages_page_reduction_pct": round3(messages_page_reduction_pct),
        "baseline_messages_since_ms": round3(baseline_messages_since_ms),
        "optimized_messages_since_ms": round3(optimized_messages_since_ms),
        "messages_since_ms": round3(optimized_messages_since_ms),
        "messages_since_reduction_pct": round3(messages_since_reduction_pct),
        "baseline_commit_snapshot_ms": round3(baseline_commit_snapshot_ms),
        "optimized_commit_snapshot_ms": round3(optimized_commit_snapshot_ms),
        "commit_snapshot_ms": round3(optimized_commit_snapshot_ms),
        "commit_snapshot_reduction_pct": round3(commit_snapshot_reduction_pct),
        "baseline_insert_messages_batch_ms": round3(baseline_insert_messages_batch_ms),
        "optimized_insert_messages_batch_ms": round3(optimized_insert_messages_batch_ms),
        "insert_messages_batch_reduction_pct": round3(insert_messages_batch_reduction_pct),
    });

    println!("{}", serde_json::to_string_pretty(&report)?);

    #[cfg(not(debug_assertions))]
    {
        if snapshot_reduction_pct < 50.0 {
            return Err(format!(
                "snapshot_reduction_pct {snapshot_reduction_pct:.2}% is below 50.0%"
            )
            .into());
        }
        if search_3plus_reduction_pct < 50.0 {
            return Err(format!(
                "search_3plus_reduction_pct {search_3plus_reduction_pct:.2}% is below 50.0%"
            )
            .into());
        }
    }

    Ok(())
}
