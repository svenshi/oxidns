// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use super::tests::sample_record_row;
use super::*;

fn step(index: usize, tag: &str) -> StepJson {
    StepJson {
        event_index: index,
        sequence_tag: "main".into(),
        node_index: Some(index),
        kind: "matcher".into(),
        tag: Some(tag.into()),
        outcome: "matched".into(),
    }
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn write(conn: &mut Connection, t: &TableNames, rows: &[PreparedRecord]) -> Vec<i64> {
    let tx = conn.transaction().unwrap();
    let ids = insert_batch(&tx, t, rows).unwrap();
    tx.commit().unwrap();
    ids
}

#[test]
fn shared_objects_survive_batches_restart_and_reclaim_last_reference() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let t = table_names("shared");
    let mut conn = open_writer_database(&path).unwrap();
    create_schema(&mut conn, &t).unwrap();
    let mut a = sample_record_row();
    a.created_at_ms = 1;
    let mut b = a.clone();
    b.created_at_ms = 2;
    let steps = vec![step(0, "a"), step(1, "a")];
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(a, steps.clone()).unwrap()],
    );
    drop(conn);
    let mut conn = open_writer_database(&path).unwrap();
    create_schema(&mut conn, &t).unwrap();
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(b, steps.clone()).unwrap()],
    );
    assert_eq!(count(&conn, &t.traces), 1);
    assert_eq!(count(&conn, &t.question_sets), 1);
    assert_eq!(count(&conn, &t.trace_steps), 2);
    assert!(
        conn.execute(&format!("DELETE FROM {}", t.traces), [])
            .is_err()
    );
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::OlderThan(2)).unwrap(),
        1
    );
    assert_eq!(count(&conn, &t.traces), 1);
    assert_eq!(count(&conn, &t.question_sets), 1);
    assert_eq!(delete_batch(&mut conn, &t, CleanupScope::All).unwrap(), 1);
    for name in [
        &t.records,
        &t.traces,
        &t.trace_steps,
        &t.question_sets,
        &t.question_items,
    ] {
        assert_eq!(count(&conn, name), 0);
    }
    assert_eq!(count(&conn, &t.meta), 3);
}

#[test]
fn identity_and_injected_collisions_preserve_complete_content() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("collision");
    create_schema(&mut conn, &t).unwrap();
    let base = sample_record_row();
    let mut variants = vec![(base.clone(), vec![step(0, "a"), step(1, "b")])];
    variants.push((base.clone(), vec![step(0, "b"), step(1, "a")]));
    let mut other = step(0, "a");
    other.outcome = "not_matched".into();
    variants.push((base.clone(), vec![other]));
    for field in ["case", "type", "class", "duplicate", "empty"] {
        let mut row = base.clone();
        match field {
            "case" => row.questions_json[0].name = "EXAMPLE.com.".into(),
            "type" => row.questions_json[0].qtype = "AAAA".into(),
            "class" => row.questions_json[0].qclass = "CH".into(),
            "duplicate" => row.questions_json.push(row.questions_json[0].clone()),
            _ => row.questions_json.clear(),
        }
        variants.push((row, vec![]));
    }
    let mut order = base.clone();
    let mut second = order.questions_json[0].clone();
    second.name = "second.".into();
    order.questions_json.push(second);
    variants.push((order.clone(), vec![]));
    order.questions_json.reverse();
    variants.push((order, vec![]));
    let prepared: Vec<_> = variants
        .iter()
        .map(|(r, s)| {
            let mut p = PreparedRecord::new(r.clone(), s.clone()).unwrap();
            p.trace_fingerprint = [0; 32];
            p.question_fingerprint = [0; 32];
            p
        })
        .collect();
    for _ in 0..2 {
        write(&mut conn, &t, &prepared);
    }
    assert_eq!(count(&conn, &t.traces), 4);
    assert_eq!(count(&conn, &t.question_sets), 8);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {} FROM {} ORDER BY id",
            record_row_select_columns(None),
            t.records
        ))
        .unwrap();
    let stored = stmt
        .query_map([], StoredRecord::read)
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for (i, r) in stored.iter().enumerate() {
        assert_eq!(
            load_steps(&conn, &t, r.trace_id).unwrap(),
            variants[i % variants.len()].1
        );
    }
    let assembled = assemble_records(&conn, &t, stored).unwrap();
    for (i, mut r) in assembled.into_iter().enumerate() {
        r.id = 0;
        assert_eq!(r, variants[i % variants.len()].0);
    }
}

#[test]
fn failed_insert_and_failed_reclamation_roll_back_whole_batch() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let t = table_names("rollback");
    create_schema(&mut conn, &t).unwrap();
    let duplicate_index = vec![step(0, "a"), step(0, "b")];
    let tx = conn.transaction().unwrap();
    assert!(
        insert_batch(
            &tx,
            &t,
            &[PreparedRecord::new(sample_record_row(), duplicate_index).unwrap()]
        )
        .is_err()
    );
    drop(tx);
    assert_eq!(count(&conn, &t.traces), 0);
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(sample_record_row(), vec![step(0, "a")]).unwrap()],
    );
    conn.execute_batch(&format!("CREATE TRIGGER fail_reclaim BEFORE DELETE ON {} BEGIN SELECT RAISE(ABORT,'injected'); END;",t.traces)).unwrap();
    assert!(delete_batch(&mut conn, &t, CleanupScope::All).is_err());
    assert_eq!(count(&conn, &t.records), 1);
    assert_eq!(count(&conn, &t.traces), 1);
    assert_eq!(count(&conn, &t.trace_steps), 1);
}

#[test]
fn inline_eviction_waits_for_active_reader() {
    // Reader operations span several SELECTs without their own transaction.
    // Dictionary reclamation must therefore exclude readers for the whole
    // deletion batch, otherwise a reader can see a record whose shared
    // questions/trace have just been removed or reused.
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("inline_reader");
    create_schema(&mut conn, &t).unwrap();
    for created_at_ms in 1..=2i64 {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }

    let coordinator = Arc::new(DatabaseCoordinator::default());
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let thread_tables = t.clone();
    let thread_coordinator = coordinator.clone();
    let handle = std::thread::spawn(move || {
        enforce_size_limit(&mut conn, &thread_tables, &thread_coordinator, Some(1), 1);
        done_tx.send(()).unwrap();
        conn
    });

    // An active reader holds shared access; the deletion batch cannot start.
    let _reader_access = coordinator.read_access().unwrap();
    assert!(
        done_rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err()
    );

    drop(_reader_access);
    done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("inline eviction should complete after the reader releases");
    let conn = handle.join().unwrap();
    assert_eq!(count(&conn, &t.records), 1);
}

#[test]
fn record_count_tracks_inserts_and_deletes() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("record_count");
    create_schema(&mut conn, &t).unwrap();
    assert_eq!(load_record_count(&conn, &t).unwrap(), 0);

    for created_at_ms in 1..=3i64 {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }
    assert_eq!(load_record_count(&conn, &t).unwrap(), 3);
    let stored: String = conn
        .query_row(
            &format!("SELECT value FROM {} WHERE key=?1", t.meta),
            [RECORD_COUNT_KEY],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "3");

    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(1)).unwrap(),
        1
    );
    assert_eq!(load_record_count(&conn, &t).unwrap(), 2);
}

#[test]
fn count_retention_scope_deletes_oldest_records() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("count_scope");
    create_schema(&mut conn, &t).unwrap();
    for created_at_ms in 1..=4i64 {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }

    // No overflow is a no-op; excess comes from the maintained count.
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(0)).unwrap(),
        0
    );
    assert_eq!(count(&conn, &t.records), 4);

    // Delete exactly the oldest N records; never over-delete below N.
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(2)).unwrap(),
        2
    );
    let remaining: Vec<i64> = conn
        .prepare(&format!(
            "SELECT created_at_ms FROM {} ORDER BY created_at_ms",
            t.records
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining, vec![3, 4]);
    // Shared dictionary entries still referenced by survivors remain.
    assert_eq!(count(&conn, &t.traces), 1);
    assert_eq!(count(&conn, &t.question_sets), 1);

    // An oversized excess is clamped to one batch and removes only what is
    // left.
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(10_000)).unwrap(),
        2
    );
    assert_eq!(count(&conn, &t.records), 0);
    assert_eq!(count(&conn, &t.traces), 0);
    assert_eq!(count(&conn, &t.question_sets), 0);
}

#[test]
fn count_eviction_never_reuses_record_ids() {
    // P2 regression. With retention_size=1, a later-started query can finish
    // first and receive id 1; an earlier slow query then receives id 2 with an
    // older created_at_ms. Count eviction keeps id 1 and evicts id 2 (the
    // current max). SQLite's default max(rowid)+1 would then reassign id 2 to
    // a different query; ids must stay unique across count-based eviction.
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("id_monotonic");
    create_schema(&mut conn, &t).unwrap();

    let mut later_started_finished_first = sample_record_row();
    later_started_finished_first.created_at_ms = 2; // query B
    let ids = write(
        &mut conn,
        &t,
        &[PreparedRecord::new(later_started_finished_first, vec![]).unwrap()],
    );
    assert_eq!(ids, vec![1]);

    let mut earlier_started_finished_later = sample_record_row();
    earlier_started_finished_later.created_at_ms = 1; // query A
    let ids = write(
        &mut conn,
        &t,
        &[PreparedRecord::new(earlier_started_finished_later, vec![]).unwrap()],
    );
    assert_eq!(ids, vec![2]);

    // retention_size=1 count eviction: keep newest (id 1), evict oldest id 2.
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(1)).unwrap(),
        1
    );
    let remaining: Vec<i64> = conn
        .prepare(&format!("SELECT id FROM {}", t.records))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining, vec![1]);
    // The evicted id 2 must not fall back to `max(rowid)+1`.
    let max_retained: i64 = conn
        .query_row(&format!("SELECT MAX(id) FROM {}", t.records), [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(max_retained, 1);

    let mut next_query = sample_record_row();
    next_query.created_at_ms = 3; // query C
    let ids = write(
        &mut conn,
        &t,
        &[PreparedRecord::new(next_query, vec![]).unwrap()],
    );
    assert_eq!(ids, vec![3], "id 2 must not be reused for a new request");
    // Distinct queries keep distinct ids; id 1 still points at query B.
    let count_distinct: i64 = conn
        .query_row(
            &format!("SELECT COUNT(DISTINCT id) FROM {}", t.records),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count_distinct, count(&conn, &t.records));
}

#[test]
fn startup_preserves_legacy_record_ids_before_cleanup() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("legacy_record_ids");
    create_schema(&mut conn, &t).unwrap();
    for created_at_ms in [2, 1] {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }
    // Reproduce a legacy v2 database without the newly maintained metadata.
    conn.execute(
        &format!("DELETE FROM {} WHERE key <> 'schema_revision'", t.meta),
        [],
    )
    .unwrap();

    initialize_record_metadata(&mut conn, &t).unwrap();
    assert_eq!(load_record_count(&conn, &t).unwrap(), 2);
    assert_eq!(
        delete_batch(&mut conn, &t, CleanupScope::Oldest(1)).unwrap(),
        1
    );
    let mut row = sample_record_row();
    row.created_at_ms = 3;
    let ids = write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    assert_eq!(ids, vec![3]);

    // Reopening an empty database must also preserve the previous high-water
    // mark.
    delete_batch(&mut conn, &t, CleanupScope::All).unwrap();
    initialize_record_metadata(&mut conn, &t).unwrap();
    let ids = write(
        &mut conn,
        &t,
        &[PreparedRecord::new(sample_record_row(), vec![]).unwrap()],
    );
    assert_eq!(ids, vec![4]);
}

#[test]
fn size_retention_cleanup_trims_to_limit_and_keeps_newest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("size-retention.db");
    let t = table_names("size_retention");
    let mut conn = open_writer_database(&path).unwrap();
    create_schema(&mut conn, &t).unwrap();
    for created_at_ms in 1..=6i64 {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }

    let result = run_cleanup(
        &mut conn,
        &path,
        &t,
        CleanupPolicy {
            cutoff_ms: 0,
            max_records: Some(2),
        },
    )
    .unwrap();

    assert_eq!(result.deleted_expired, 0);
    assert_eq!(result.deleted_overflow, 4);
    assert_eq!(result.deleted_records, 4);
    let remaining: Vec<i64> = conn
        .prepare(&format!(
            "SELECT created_at_ms FROM {} ORDER BY created_at_ms",
            t.records
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining, vec![5, 6]);
    // The shared trace/question set is still referenced by the survivors.
    assert_eq!(count(&conn, &t.traces), 1);
    assert_eq!(count(&conn, &t.question_sets), 1);
    assert_eq!(result.space.after.freelist_count, 0);
}

#[test]
fn size_and_time_thresholds_combine_in_one_cleanup_pass() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("combined_retention");
    create_schema(&mut conn, &t).unwrap();
    for created_at_ms in 1..=6i64 {
        let mut row = sample_record_row();
        row.created_at_ms = created_at_ms;
        write(&mut conn, &t, &[PreparedRecord::new(row, vec![]).unwrap()]);
    }

    // Time retention removes 1..2 first; the size threshold then trims the
    // oldest survivor so exactly the newest three records remain.
    let result = run_cleanup(
        &mut conn,
        Path::new("/nonexistent/query-recorder-combined.sqlite"),
        &t,
        CleanupPolicy {
            cutoff_ms: 3,
            max_records: Some(3),
        },
    )
    .unwrap();

    assert_eq!(result.deleted_expired, 2);
    assert_eq!(result.deleted_overflow, 1);
    assert_eq!(result.deleted_records, 3);
    let remaining: Vec<i64> = conn
        .prepare(&format!(
            "SELECT created_at_ms FROM {} ORDER BY created_at_ms",
            t.records
        ))
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(remaining, vec![4, 5, 6]);
}

#[test]
fn missing_shared_references_are_errors() {
    for missing in ["trace", "questions"] {
        let mut conn = Connection::open_in_memory().unwrap();
        let t = table_names(missing);
        create_schema(&mut conn, &t).unwrap();
        write(
            &mut conn,
            &t,
            &[PreparedRecord::new(sample_record_row(), vec![]).unwrap()],
        );
        conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        conn.execute(
            &format!(
                "DELETE FROM {}",
                if missing == "trace" {
                    &t.traces
                } else {
                    &t.question_sets
                }
            ),
            [],
        )
        .unwrap();
        let stored = conn
            .query_row(
                &format!(
                    "SELECT {} FROM {}",
                    record_row_select_columns(None),
                    t.records
                ),
                [],
                StoredRecord::read,
            )
            .unwrap();
        assert!(assemble_records(&conn, &t, vec![stored]).is_err());
    }
}

#[test]
fn schema_revision_and_v1_are_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let mut conn = open_writer_database(&path).unwrap();
    conn.execute_batch(include_str!("fixtures/v1.sql")).unwrap();
    write_v1(&mut conn, &[(sample_record_row(), vec![step(0, "legacy")])]);
    conn.execute("INSERT INTO meta VALUES ('old-marker','untouched')", [])
        .unwrap();
    let schema: String = conn
        .query_row(
            "SELECT group_concat(sql) FROM sqlite_schema WHERE sql IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let t = table_names("legacy");
    create_schema(&mut conn, &t).unwrap();
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(sample_record_row(), vec![]).unwrap()],
    );
    run_cleanup(
        &mut conn,
        &path,
        &t,
        CleanupPolicy {
            cutoff_ms: i64::MAX,
            max_records: None,
        },
    )
    .unwrap();
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(sample_record_row(), vec![]).unwrap()],
    );
    run_clear_history(&mut conn, &path, &t, &Arc::new(Mutex::new(VecDeque::new()))).unwrap();
    drop(conn);
    let mut conn = open_writer_database(&path).unwrap();
    create_schema(&mut conn, &t).unwrap();
    let preserved:String=conn.query_row("SELECT group_concat(sql) FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'qr_%'",[],|r|r.get(0)).unwrap();
    assert_eq!(schema, preserved);
    assert_eq!(count(&conn, "meta"), 1);
    assert_eq!(count(&conn, "records"), 1);
    assert_eq!(count(&conn, "steps"), 1);
    assert_eq!(count(&conn, "questions"), 1);
    conn.execute(&format!("UPDATE {} SET value='99'", t.meta), [])
        .unwrap();
    assert!(create_schema(&mut conn, &t).is_err());
    assert_eq!(count(&conn, &t.meta), 3);
    conn.execute(&format!("DROP TABLE {}", t.question_items), [])
        .unwrap();
    assert!(create_schema(&mut conn, &t).is_err());
}

#[test]
fn full_response_snapshot_roundtrips_all_sections_and_opaque_payloads() {
    let mut record = sample_record_row();
    let mut rr = record.answers_json[0].clone();
    for (kind, payload) in [
        ("TXT", serde_json::json!({"texts":["a".repeat(3000),"b"]})),
        ("RRSIG", serde_json::json!({"signature":[0,255,128]})),
        (
            "Unknown",
            serde_json::json!({"type":65400,"bytes":[0,255,1]}),
        ),
    ] {
        rr.rr_type = kind.into();
        rr.payload_kind = kind.into();
        rr.payload = payload;
        rr.ttl += 1;
        record.answers_json.push(rr.clone());
    }
    record.authorities_json = record.answers_json.clone();
    record.additionals_json = record.answers_json.clone();
    record.signature_json = record.answers_json.clone();
    record.req_edns_json.as_mut().unwrap().options[0].payload =
        serde_json::json!({"bytes":[0,255,128]});
    let compressed = super::super::payload::EncodedPayload::encode(&record).unwrap();
    assert_eq!(compressed.codec, 1);
    let raw =
        super::super::payload::EncodedPayload::encode_with_compression(&record, false).unwrap();
    assert_eq!(compressed.decode().unwrap(), raw.decode().unwrap());
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("response");
    create_schema(&mut conn, &t).unwrap();
    write(
        &mut conn,
        &t,
        &[PreparedRecord::new(record.clone(), vec![]).unwrap()],
    );
    let stored = conn
        .query_row(
            &format!(
                "SELECT {} FROM {}",
                record_row_select_columns(None),
                t.records
            ),
            [],
            StoredRecord::read,
        )
        .unwrap();
    record.id = 1;
    assert_eq!(
        assemble_records(&conn, &t, vec![stored]).unwrap(),
        vec![record]
    );
}

// Retained only as a benchmark/legacy-fixture writer, never called by
// production.
fn write_v1(conn: &mut Connection, details: &[(RecordRow, Vec<StepJson>)]) {
    let encoded: Vec<_> = details
        .iter()
        .map(|(r, steps)| {
            let serde_json::Value::Object(mut fields) = serde_json::to_value(r).unwrap() else {
                unreachable!()
            };
            fields.remove("id");
            let (columns, values): (Vec<_>, Vec<_>) = fields
                .into_iter()
                .map(|(k, v)| {
                    let value = if k.ends_with("_json") && !v.is_null() {
                        Value::Text(v.to_string())
                    } else {
                        match v {
                            serde_json::Value::Null => Value::Null,
                            serde_json::Value::String(s) => Value::Text(s),
                            serde_json::Value::Bool(b) => Value::Integer(i64::from(b)),
                            serde_json::Value::Number(n) => Value::Integer(n.as_i64().unwrap()),
                            _ => unreachable!(),
                        }
                    };
                    (k, value)
                })
                .unzip();
            (columns, values, steps, &r.questions_json)
        })
        .collect();
    let tx = conn.transaction().unwrap();
    for (columns, values, steps, questions) in encoded {
        tx.prepare_cached(&format!(
            "INSERT INTO records ({}) VALUES ({})",
            columns.join(","),
            vec!["?"; values.len()].join(",")
        ))
        .unwrap()
        .execute(params_from_iter(values))
        .unwrap();
        let id = tx.last_insert_rowid();
        for s in steps {
            tx.prepare_cached("INSERT INTO steps VALUES (?,?,?,?,?,?,?)")
                .unwrap()
                .execute(params![
                    id,
                    s.event_index as i64,
                    s.sequence_tag,
                    s.node_index.map(|v| v as i64),
                    s.kind,
                    s.tag,
                    s.outcome
                ])
                .unwrap();
        }
        for (i, q) in questions.iter().enumerate() {
            tx.prepare_cached("INSERT INTO questions VALUES (?,?,?,?,?)")
                .unwrap()
                .execute(params![
                    id,
                    i as i64,
                    q.name.to_ascii_lowercase(),
                    q.qtype,
                    q.qclass
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
}

#[test]
#[ignore = "manual disk/throughput comparison; run with --ignored --nocapture"]
fn benchmark_storage_variants() {
    use std::time::Instant;
    const N: usize = 2000;
    println!(
        "scenario,variant,records,db_bytes,bytes_per_record,write_records_s,page_100_us,stats_us"
    );
    for scenario in [
        "repeated",
        "no_steps",
        "unique_questions",
        "unique_questions_no_steps",
        "empty_response",
        "unique_paths",
        "large_response",
        "entropy",
    ] {
        let details: Vec<_> = (0..N)
            .map(|i| {
                let mut r = sample_record_row();
                r.created_at_ms += i as i64;
                r.request_id = i as u16;
                let mut steps: Vec<_> = (0..12).map(|n| step(n, &format!("plugin_{n}"))).collect();
                match scenario {
                    "no_steps" => steps.clear(),
                    "unique_questions" => r.questions_json[0].name = format!("q{i}.example.com."),
                    "unique_questions_no_steps" => {
                        r.questions_json[0].name = format!("q{i}.example.com.");
                        steps.clear();
                    }
                    "empty_response" => {
                        steps.clear();
                        r.req_edns_json = None;
                        r.resp_edns_json = None;
                        r.answers_json.clear();
                        r.answer_count = 0;
                        r.has_response = false;
                        r.rcode = None;
                        r.resp_aa = None;
                        r.resp_tc = None;
                        r.resp_ra = None;
                        r.resp_ad = None;
                        r.resp_cd = None;
                    }
                    "unique_paths" => {
                        for s in &mut steps {
                            s.sequence_tag = format!("unique_{i}");
                        }
                    }
                    "large_response" => {
                        r.answers_json = vec![r.answers_json[0].clone(); 32];
                        r.answer_count = 32;
                    }
                    "entropy" => {
                        let mut state = i as u64 + 1;
                        let text: String = (0..8192)
                            .map(|_| {
                                state ^= state << 13;
                                state ^= state >> 7;
                                state ^= state << 17;
                                char::from(b'!' + (state % 90) as u8)
                            })
                            .collect();
                        r.answers_json[0].payload = serde_json::json!({"opaque":text});
                    }
                    _ => {}
                }
                (r, steps)
            })
            .collect();
        for variant in ["v1", "v2_raw", "v2_zlib"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("bench.db");
            let mut conn = open_writer_database(&path).unwrap();
            let t = table_names("bench");
            if variant == "v1" {
                conn.execute_batch(include_str!("fixtures/v1.sql")).unwrap();
            } else {
                create_schema(&mut conn, &t).unwrap();
            }
            let start = Instant::now();
            for batch in details.chunks(128) {
                if variant == "v1" {
                    write_v1(&mut conn, batch);
                } else {
                    let prepared: Vec<_> = batch
                        .iter()
                        .map(|(r, s)| {
                            PreparedRecord::with_compression(
                                r.clone(),
                                s.clone(),
                                variant != "v2_raw",
                            )
                            .unwrap()
                        })
                        .collect();
                    write(&mut conn, &t, &prepared);
                }
            }
            let throughput = N as f64 / start.elapsed().as_secs_f64();
            checkpoint_wal(&conn).unwrap();
            let bytes = std::fs::metadata(&path).unwrap().len();
            let start = Instant::now();
            for _ in 0..20 {
                if variant == "v1" {
                    let mut stmt=conn.prepare("SELECT questions_json,req_edns_json,answers_json,authorities_json,additionals_json,signature_json,resp_edns_json FROM records ORDER BY created_at_ms DESC,id DESC LIMIT 100").unwrap();
                    let mut rows = stmt.query([]).unwrap();
                    while let Some(row) = rows.next().unwrap() {
                        for i in 0..7 {
                            if let Some(json) = row.get::<_, Option<String>>(i).unwrap() {
                                std::hint::black_box(
                                    serde_json::from_str::<serde_json::Value>(&json).unwrap(),
                                );
                            }
                        }
                    }
                } else {
                    let mut stmt = conn
                        .prepare(&format!(
                            "SELECT {} FROM {} ORDER BY created_at_ms DESC,id DESC LIMIT 100",
                            record_row_select_columns(None),
                            t.records
                        ))
                        .unwrap();
                    let rows = stmt
                        .query_map([], StoredRecord::read)
                        .unwrap()
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .unwrap();
                    std::hint::black_box(assemble_records(&conn, &t, rows).unwrap());
                }
            }
            let page_us = start.elapsed().as_micros() / 20;
            let (records, steps, reference) = if variant == "v1" {
                ("records", "steps", "r.id")
            } else {
                (t.records.as_str(), t.trace_steps.as_str(), "r.trace_id")
            };
            let step_ref = if variant == "v1" {
                "record_id"
            } else {
                "trace_id"
            };
            let sql = format!(
                "WITH sample AS (SELECT * FROM {records} ORDER BY created_at_ms DESC,id DESC LIMIT 10000) SELECT s.tag,COUNT(*),COUNT(DISTINCT r.id) FROM sample r JOIN {steps} s ON s.{step_ref}={reference} GROUP BY s.tag"
            );
            let start = Instant::now();
            for _ in 0..10 {
                let mut stmt = conn.prepare(&sql).unwrap();
                let mut rows = stmt.query([]).unwrap();
                while rows.next().unwrap().is_some() {}
            }
            let stats_us = start.elapsed().as_micros() / 10;
            println!(
                "{scenario},{variant},{N},{bytes},{:.1},{throughput:.0},{page_us},{stats_us}",
                bytes as f64 / N as f64
            );
            if let Ok(mut stmt) =
                conn.prepare("SELECT name,SUM(pgsize) FROM dbstat GROUP BY name ORDER BY name")
            {
                let sizes = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                println!("objects,{scenario},{variant},{sizes:?}");
            }
            let plan=conn.prepare(&format!("EXPLAIN QUERY PLAN SELECT id FROM {records} ORDER BY created_at_ms DESC,id DESC LIMIT 100")).unwrap().query_map([],|r|r.get::<_,String>(3)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
            println!("plan,{scenario},{variant},{plan:?}");
        }
    }
}

#[test]
fn query_plans_use_the_retained_indexes() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("plans");
    create_schema(&mut conn, &t).unwrap();
    for (sql, index) in [
        (
            format!(
                "SELECT id FROM {} ORDER BY created_at_ms DESC,id DESC LIMIT 100",
                t.records
            ),
            format!("{}_created_at_idx", t.records),
        ),
        (
            format!(
                "SELECT id FROM {} WHERE rcode='noerror' COLLATE NOCASE",
                t.records
            ),
            format!("{}_rcode_idx", t.records),
        ),
        (
            format!(
                "SELECT trace_id FROM {} WHERE kind='matcher' AND tag='test' AND outcome='matched'",
                t.trace_steps
            ),
            format!("{}_matcher_idx", t.trace_steps),
        ),
        (
            format!(
                "SELECT question_set_id FROM {} WHERE qtype='AAAA'",
                t.question_items
            ),
            format!("{}_qtype_idx", t.question_items),
        ),
        (
            format!("SELECT id FROM {} WHERE trace_id=1", t.records),
            format!("{}_trace_idx", t.records),
        ),
        (
            format!("SELECT id FROM {} WHERE question_set_id=1", t.records),
            format!("{}_question_set_idx", t.records),
        ),
    ] {
        let plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n");
        assert!(plan.contains(&index), "{sql}: {plan}");
    }
}

#[test]
fn schema_initialization_failure_is_atomic() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("atomic");
    conn.execute_batch(&format!("CREATE VIEW {} AS SELECT 1", t.question_sets))
        .unwrap();
    assert!(create_schema(&mut conn, &t).is_err());
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
}

#[test]
#[ignore = "manual bounded statistics scan and query-plan diagnostic"]
fn benchmark_bounded_statistics_filters() {
    let mut conn = Connection::open_in_memory().unwrap();
    let t = table_names("bounded_stats_diagnostic");
    create_schema(&mut conn, &t).unwrap();
    let mut common = sample_record_row();
    common.created_at_ms = 0;
    common.client_ip = "192.0.2.1".into();
    common.questions_json[0].name = "common.example.".into();
    let mut rare = common.clone();
    rare.client_ip = "192.0.2.99".into();
    rare.questions_json[0].name = "rare.example.".into();
    write(
        &mut conn,
        &t,
        &[
            PreparedRecord::new(common, vec![step(0, "common")]).unwrap(),
            PreparedRecord::new(rare, vec![step(0, "rare")]).unwrap(),
        ],
    );
    // Clone persistent rows only: this disposable read-only diagnostic does not
    // reclaim dictionaries.
    let columns = &super::super::persistence::RECORD_COLUMNS[1..];
    let values = columns
        .iter()
        .map(|column| {
            if *column == "created_at_ms" {
                "?".to_string()
            } else {
                format!("r.{column}")
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    let insert = format!(
        "INSERT INTO {} ({}) SELECT {values} FROM {} r WHERE id = 1",
        t.records,
        columns.join(","),
        t.records
    );
    {
        let tx = conn.transaction().unwrap();
        {
            let mut stmt = tx.prepare(&insert).unwrap();
            for timestamp in 1..=100_000 {
                stmt.execute([timestamp]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    for (name, filter, expected) in [
        ("time", QueryRecordFilter::default(), 10_000),
        (
            "domain_contains",
            QueryRecordFilter {
                qname: Some("rare".into()),
                ..Default::default()
            },
            1,
        ),
        (
            "domain_exact",
            QueryRecordFilter {
                qname_exact: Some("rare.example.".into()),
                ..Default::default()
            },
            1,
        ),
        (
            "client_contains",
            QueryRecordFilter {
                client_ip: Some("192.0.2.99".into()),
                ..Default::default()
            },
            1,
        ),
        (
            "client_exact",
            QueryRecordFilter {
                client_ip_exact: Some("192.0.2.99".into()),
                ..Default::default()
            },
            1,
        ),
        (
            "matcher_rare",
            QueryRecordFilter {
                matcher_tag: Some("rare".into()),
                ..Default::default()
            },
            1,
        ),
    ] {
        let (clauses, params) =
            record_filter_clauses("r", &t, Some(0), Some(100_000), &filter).unwrap();
        let where_sql = join_clauses(&clauses);
        let old_sql = format!(
            "WITH sample_records AS (SELECT r.id, r.created_at_ms FROM {} r WHERE {where_sql} ORDER BY r.created_at_ms DESC, r.id DESC LIMIT ?) SELECT COUNT(*) FROM sample_records",
            t.records
        );
        let new_sql = format!(
            "WITH {} SELECT sample_size FROM totals",
            stats_sample_ctes(&t.records, &where_sql, "r.id")
        );
        for (version, sql, limit) in [("before", old_sql, 10_000), ("after", new_sql, 10_001)] {
            let mut bindings = params.clone();
            bindings.push(Value::Integer(limit));
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(params_from_iter(bindings.clone()), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("; ");
            assert!(plan.contains("_idx"), "{name}: {plan}");
            let mut stmt = conn.prepare(&sql).unwrap();
            let start = std::time::Instant::now();
            let size: i64 = stmt
                .query_row(params_from_iter(bindings), |row| row.get(0))
                .unwrap();
            assert_eq!(size, expected);
            eprintln!(
                "{name}/{version}: elapsed={:?}, vm_steps={}, fullscan_steps={}, plan={plan}",
                start.elapsed(),
                stmt.get_status(rusqlite::StatementStatus::VmStep),
                stmt.get_status(rusqlite::StatementStatus::FullscanStep)
            );
        }
    }
}
