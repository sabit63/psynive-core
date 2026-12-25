use super::{message, remove_recorded_input, response, setup};
use crate::{
    Cancel, Error, InputId, MemorySource, Psynive, consolidation::SHARED_SUPPORT,
    context::SAID_MESSAGES, forget::UNCLEANED_INPUTS, reflection::earlier_sql_from,
};
use std::collections::{BTreeSet, HashSet};

fn user_indexes(sdk: &Psynive) -> BTreeSet<String> {
    sdk.db
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'index' AND sql IS NOT NULL")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn open_restores_each_index_declared_in_schema() {
    let schema = include_str!("../src/schema.sql");
    let expected: BTreeSet<_> = schema
        .split(';')
        .filter_map(|statement| {
            let words: Vec<_> = statement.split_whitespace().collect();
            match words.as_slice() {
                ["CREATE", "INDEX", "IF", "NOT", "EXISTS", name, ..]
                | ["CREATE", "UNIQUE", "INDEX", "IF", "NOT", "EXISTS", name, ..] => {
                    Some((*name).to_owned())
                }
                _ => None,
            }
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut sdk = Psynive::open(dir.path()).unwrap();
    assert!(!expected.is_empty());
    assert_eq!(user_indexes(&sdk), expected);

    // Leave the schema version and columns current so only the index check can trigger repair.
    for name in &expected {
        sdk.db
            .execute(&format!("DROP INDEX \"{name}\""), [])
            .unwrap();
        drop(sdk);
        sdk = Psynive::open(dir.path()).unwrap();
        assert_eq!(user_indexes(&sdk), expected, "after dropping {name}");
    }
}

#[test]
fn input_checks_span_batches_and_preserve_repeated_hits() {
    let (_dir, sdk) = setup();
    let first = message(&sdk, 1).input_id;
    let reply = response(&sdk, 2);
    let forgotten = message(&sdk, 3).input_id;
    sdk.db
        .execute(
            "INSERT INTO forgotten_input(input_id) VALUES (?)",
            [forgotten],
        )
        .unwrap();
    let mut ids = vec![InputId::from_bytes([0; 16]); 500];
    ids[0] = first;
    ids.extend([reply, first, forgotten]);
    let mut sources = sdk.conversation_sources("alice", &ids).unwrap();
    assert_eq!(sources.get(first).unwrap(), Some(MemorySource::Utterance));
    assert_eq!(sources.get(reply).unwrap(), Some(MemorySource::Reply));
    assert_eq!(sources.get(first).unwrap(), Some(MemorySource::Utterance));
    assert_eq!(sources.get(forgotten).unwrap(), None);
    assert_eq!(sources.get(ids[1]).unwrap(), None);
    assert_eq!(
        sdk.forgotten_inputs(&ids).unwrap(),
        HashSet::from([forgotten])
    );
    assert_eq!(
        sdk.conversation_sources("bob", &ids)
            .unwrap()
            .get(first)
            .unwrap(),
        None
    );
}

#[test]
fn missing_anchor_precedes_an_invalid_owner_later_in_the_window() {
    let (_dir, sdk) = setup();
    let anchor = message(&sdk, 1).input_id;
    let later = response(&sdk, 2);
    remove_recorded_input(&sdk, anchor);
    sdk.db
        .pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    sdk.db
        .execute(
            "UPDATE recorded_input SET owner = 'invalid' WHERE input_id = ?",
            [later],
        )
        .unwrap();
    let cancel = Cancel::new();
    assert!(matches!(
        sdk.memory_context("alice", anchor, 0, 1, &cancel),
        Err(Error::UtteranceMissing)
    ));
    assert!(matches!(
        sdk.memory_context("alice", later, 1, 0, &cancel),
        Err(Error::Invalid("owner"))
    ));
}

fn plan(sql: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    plan_on(&sdk, sql)
}

fn plan_on(sdk: &Psynive, sql: &str) -> String {
    let mut stmt = sdk
        .db
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let mut rows = stmt.raw_query();
    let mut steps = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        steps.push(row.get::<_, String>(3).unwrap());
    }
    steps.join("\n")
}

#[test]
fn pending_forgetting_uses_the_partial_index() {
    let plan = plan(UNCLEANED_INPUTS);
    assert!(plan.contains("forgotten_input_uncleaned"), "{plan}");
}

#[test]
fn said_messages_start_from_belief_ledgers() {
    let plan = plan(SAID_MESSAGES);
    assert!(!plan.contains("trace_by_partner"), "{plan}");
    assert!(
        plan.contains("belief_source_by_belief (belief_id=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH b USING PRIMARY KEY (belief_id=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH t USING INTEGER PRIMARY KEY"),
        "{plan}"
    );
}

#[test]
fn shared_evidence_starts_from_belief_ledgers() {
    let dir = tempfile::tempdir().unwrap();
    let host = std::sync::Arc::new(memnive_core::Core::open(dir.path().join("host.db")).unwrap());
    let sdk = crate::SharedPersona::open(dir.path(), host).unwrap();
    let plan = plan_on(&sdk.0, crate::shared::BELIEF_EVIDENCE);
    assert!(!plan.contains("trace_by_partner"), "{plan}");
    assert!(
        plan.contains("belief_source_by_belief (belief_id=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH l USING PRIMARY KEY (belief_id=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH t USING INTEGER PRIMARY KEY"),
        "{plan}"
    );
    assert!(
        plan.lines()
            .any(|step| step.starts_with("SEARCH s ") && step.contains("(utterance_id=?)")),
        "{plan}"
    );
}

#[test]
fn shared_earlier_candidates_use_the_partner_index() {
    let dir = tempfile::tempdir().unwrap();
    let host = std::sync::Arc::new(memnive_core::Core::open(dir.path().join("host.db")).unwrap());
    let sdk = crate::SharedPersona::open(dir.path(), host).unwrap();
    let plan = plan_on(
        &sdk.0,
        &earlier_sql_from(sdk.0.text_traces(), false, false, 0),
    );
    assert!(plan.contains("trace_by_partner (partner_id=?)"), "{plan}");
    assert!(!plan.contains("SCAN "), "{plan}");
}

#[test]
fn earlier_utterances_seek_to_the_time_bound() {
    for reviewed in [false, true] {
        let partner = plan(&earlier_sql_from("experience_trace", true, reviewed, 0));
        assert!(
            partner.contains("trace_by_partner (partner_id=? AND occurred_at<?"),
            "{partner}"
        );
        let sessions = plan(&earlier_sql_from("experience_trace", true, reviewed, 3));
        assert_eq!(
            sessions
                .matches("trace_by_session (partner_id=? AND session_id=? AND occurred_at<?")
                .count(),
            3,
            "{sessions}"
        );
    }
}

#[test]
fn shared_support_starts_from_counter_ledgers() {
    let plan = plan(SHARED_SUPPORT);
    assert!(!plan.contains("trace_by_partner"), "{plan}");
    assert!(
        plan.contains("SEARCH counter USING PRIMARY KEY (belief_id=?)"),
        "{plan}"
    );
    assert!(
        plan.contains("SEARCH t USING INTEGER PRIMARY KEY"),
        "{plan}"
    );
    assert!(
        plan.contains("belief_trace_by_trace (trace_id=?)"),
        "{plan}"
    );
}

#[test]
fn persona_connection_preserves_safety_settings() {
    let dir = tempfile::tempdir().unwrap();
    let sdk = Psynive::open(dir.path()).unwrap();
    let db = &sdk.db;
    assert!(
        db.db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG)
            .unwrap()
    );
    for (pragma, expected) in [
        ("busy_timeout", 5000),
        ("foreign_keys", 1),
        ("secure_delete", 1),
        ("synchronous", 2),
    ] {
        assert_eq!(
            db.pragma_query_value(None, pragma, |row| row.get::<_, i32>(0))
                .unwrap(),
            expected,
            "{pragma}"
        );
    }
    let mode: String = db
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let mut tables = db
        .prepare(
            "SELECT name, strict, wr,
                    (SELECT count(*) = 1 AND min(type) = 'INTEGER'
                     FROM pragma_table_info(t.name) WHERE pk > 0)
             FROM pragma_table_list AS t
             WHERE schema = 'main' AND type = 'table' AND name NOT GLOB 'sqlite_*'",
        )
        .unwrap();
    let mut rows = tables.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let name: String = row.get(0).unwrap();
        assert_eq!(row.get::<_, i32>(1).unwrap(), 1, "{name}");
        let integer_pk: bool = row.get(3).unwrap();
        assert_eq!(row.get::<_, bool>(2).unwrap(), !integer_pk, "{name}");
    }
}

#[test]
fn current_schema_switches_to_wal_without_rebuilding_tables() {
    let dir = tempfile::tempdir().unwrap();
    let db = rusqlite::Connection::open(dir.path().join("persona.db")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode = DELETE;
         CREATE TABLE partner (partner_id TEXT PRIMARY KEY NOT NULL, scope_id BLOB NOT NULL UNIQUE);
         INSERT INTO partner VALUES ('alice', zeroblob(16));
         PRAGMA user_version = 2;",
    )
    .unwrap();
    drop(db);

    let sdk = Psynive::open(dir.path()).unwrap();
    let mode: String = sdk
        .db
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let (version, rowid): (i32, i64) = sdk
        .db
        .query_row(
            "SELECT (SELECT user_version FROM pragma_user_version), rowid
             FROM partner WHERE partner_id = 'alice'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(version, 2);
    assert_eq!(rowid, 1);
}

#[test]
fn deletions_truncate_the_persona_wal_after_commit() {
    let (dir, mut sdk) = setup();
    let wal_size = || dir.path().join("persona.db-wal").metadata().unwrap().len();
    let belief_id = super::consolidation::source(&sdk, "alice");
    assert!(wal_size() > 0);
    super::admin::commit(&sdk, crate::AdminChange::DeleteBelief { belief_id });
    assert_eq!(wal_size(), 0);

    let id = message(&sdk, 1).input_id;
    assert!(wal_size() > 0);
    // Stop before the memory_cleaned update writes new WAL frames.
    super::interrupt_after_commit(&mut sdk, "alice", &[id]);
    assert_eq!(wal_size(), 0);
}

#[test]
fn reader_blocking_wal_truncation_does_not_fail_deletion() {
    let (dir, sdk) = setup();
    let belief_id = super::consolidation::source(&sdk, "alice");
    sdk.db.busy_timeout(std::time::Duration::ZERO).unwrap();
    let reader = rusqlite::Connection::open(dir.path().join("persona.db")).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM belief").unwrap();

    super::admin::commit(&sdk, crate::AdminChange::DeleteBelief { belief_id });
    assert!(dir.path().join("persona.db-wal").metadata().unwrap().len() > 0);
    super::forget::absent(&sdk, belief_id);
}
