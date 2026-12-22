//! The crate and the contract cannot drift apart unnoticed.
//!
//! This test reads docs/reference/data.md, takes every ```sql block and
//! checks it against this crate:
//!   block 1 (the schema)            == the result of the migrations, after the
//!                                      changes data.md does not hold yet
//!                                      (`schema::AWAITING_CONTRACT`, each named by
//!                                      its reading for contracts revision 4)
//!   block 2 (statement shapes S1…)  == the SQL text the crate runs, and
//!                                      every shape compiles on the schema
//!   block 3 (the worked example)    runs on the schema with the stated result
//!
//! A new sql block in data.md, a changed column, a changed statement shape:
//! each makes this test fail until the crate follows (or the other way
//! round).
//!
//! It lives inside the crate (not under tests/) because it needs the SQL
//! text, and the public API exposes none.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rusqlite::Connection;

use crate::schema;

fn data_md() -> String {
    let path = std::env::var_os("HERD_DATA_MD")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/data.md")
        });
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read the contract at {}: {e}", path.display()))
}

fn sql_blocks(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in md.lines() {
        match &mut current {
            None if line.trim() == "```sql" => current = Some(String::new()),
            Some(block) if line.trim() == "```" => {
                out.push(std::mem::take(block));
                current = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    out
}

fn normalize(sql: &str) -> String {
    sql.lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(';')
        .trim()
        .to_string()
}

fn migrated() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    for (name, sql) in schema::migration_sql() {
        c.execute_batch(sql)
            .unwrap_or_else(|e| panic!("migration {name}: {e}"));
    }
    c
}

/// Everything that defines a schema: the stored definitions, the columns as
/// the engine understood them, and the rows the schema ships with.
fn describe(c: &Connection) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut tables = Vec::new();
    let mut st = c
        .prepare("SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema ORDER BY 1, 2")
        .unwrap();
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .unwrap();
    for row in rows {
        let (kind, name, table, sql) = row.unwrap();
        if kind == "table" {
            tables.push(name.clone());
        }
        out.insert(format!("{kind} {name} on {table}"), normalize(&sql));
    }
    for t in tables {
        let mut st = c.prepare(&format!("PRAGMA table_xinfo({t})")).unwrap();
        let cols: Vec<String> = st
            .query_map([], |r| {
                Ok(format!(
                    "{}:{}:{}:notnull={}:default={:?}:pk={}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        out.insert(format!("columns of {t}"), cols.join(" | "));
        let mut st = c.prepare(&format!("SELECT * FROM {t} ORDER BY 1")).unwrap();
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        let mut dump = Vec::new();
        while let Some(r) = rows.next().unwrap() {
            let vals: Vec<String> = (0..n)
                .map(|i| format!("{:?}", r.get_ref(i).unwrap()))
                .collect();
            dump.push(vals.join(","));
        }
        out.insert(format!("rows of {t}"), dump.join(" | "));
    }
    out
}

#[test]
fn data_md_has_the_three_sql_blocks_this_test_knows() {
    let blocks = sql_blocks(&data_md());
    assert_eq!(
        blocks.len(),
        3,
        "data.md has {} sql blocks; this test knows three (schema, statement shapes, worked \
         example). Extend src/contract_check.rs for the new one.",
        blocks.len()
    );
    assert!(blocks[0].contains("CREATE TABLE events"));
    assert!(blocks[1].contains("-- S1 "));
    assert!(blocks[2].contains("BEGIN;"));
}

#[test]
fn the_migrations_produce_exactly_the_schema_of_data_md() {
    let blocks = sql_blocks(&data_md());
    let contract = Connection::open_in_memory().unwrap();
    contract
        .execute_batch(&blocks[0])
        .expect("the schema block of data.md runs");
    // Migrations whose change data.md does not hold yet go on top of the contract. Each is
    // listed in `schema::AWAITING_CONTRACT`. Once data.md holds the change, running
    // the migration again fails here and the entry must go.
    let migrations = schema::migration_sql();
    for (name, label) in schema::AWAITING_CONTRACT {
        let (_, sql) = migrations
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("AWAITING_CONTRACT names {name}, which is no migration"));
        contract.execute_batch(sql).unwrap_or_else(|e| {
            panic!(
                "{name} ({label}) no longer applies to data.md's schema ({e}); if data.md now \
                 holds it, remove it from schema::AWAITING_CONTRACT"
            )
        });
    }
    // Only the first migration and the awaited ones: a later migration not listed makes the
    // schemas differ below.
    assert!(
        schema::AWAITING_CONTRACT
            .iter()
            .all(|(name, _)| *name != migrations[0].0),
        "migration 0001 is data.md's schema itself"
    );
    let want = describe(&contract);
    let have = describe(&migrated());
    assert_eq!(
        want.len(),
        have.len(),
        "different sets of tables and indexes"
    );
    for (key, w) in &want {
        let h = have
            .get(key)
            .unwrap_or_else(|| panic!("the migrations lack: {key}"));
        assert_eq!(
            h, w,
            "{key} differs between the migrations (left) and data.md (right)"
        );
    }
    assert!(want.contains_key("table events on events"));
    assert!(want.contains_key("columns of commands"));
    // The tables of data.md's block, `lit_holds` of the awaited migration 0006 and the three
    // tables of the cost ledger of 0008.
    assert_eq!(
        want.iter().filter(|(k, _)| k.starts_with("table ")).count(),
        18
    );
    // The schema version the crate writes is the number of the last migration.
    assert_eq!(schema::migration_sql().len() as i64, schema::SCHEMA_VERSION);
}

#[test]
fn every_statement_shape_of_data_md_is_the_sql_the_crate_runs() {
    let blocks = sql_blocks(&data_md());
    // "-- S5 record intent …" starts a shape; the statement follows.
    let mut contract: BTreeMap<String, String> = BTreeMap::new();
    let mut label: Option<String> = None;
    let mut body = String::new();
    for line in blocks[1].lines() {
        if let Some(rest) = line.strip_prefix("-- S") {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                if let Some(l) = label.take() {
                    contract.insert(l, normalize(&body));
                }
                label = Some(format!("S{digits}"));
                body.clear();
                continue;
            }
        }
        body.push_str(line);
        body.push('\n');
    }
    if let Some(l) = label {
        contract.insert(l, normalize(&body));
    }
    assert_eq!(
        contract.len(),
        15,
        "data.md names {:?}",
        contract.keys().collect::<Vec<_>>()
    );

    let ours: BTreeMap<String, String> = schema::contract_statements()
        .into_iter()
        .map(|(name, sql)| (name.to_string(), normalize(sql)))
        .collect();
    assert_eq!(
        ours.keys().collect::<Vec<_>>(),
        contract.keys().collect::<Vec<_>>(),
        "the crate and data.md name different statement shapes"
    );
    let db = migrated();
    for (name, want) in &contract {
        assert_eq!(
            &ours[name], want,
            "{name}: the crate (left) and data.md (right) differ"
        );
        db.prepare(want)
            .unwrap_or_else(|e| panic!("{name} does not compile on the schema: {e}"));
    }
}

#[test]
fn the_worked_example_of_data_md_runs_on_the_migrated_schema() {
    let blocks = sql_blocks(&data_md());
    let db = migrated();
    db.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    db.execute_batch(&blocks[2])
        .expect("the worked example runs");
    let events: Vec<(String, String, Option<String>)> = db
        .prepare(
            "SELECT machine_id || '.' || epoch || '.' || seq, kind, json_extract(payload, '$.to')
             FROM events ORDER BY seq",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        events,
        [
            (
                "7f3a9c21.b4e10c55.1".to_string(),
                "item.milestone".to_string(),
                None
            ),
            (
                "7f3a9c21.b4e10c55.2".to_string(),
                "item.state".to_string(),
                Some("draft".to_string())
            ),
        ]
    );
    let (status, pause): (String, String) = db
        .query_row(
            "SELECT status, (SELECT value FROM policy_state WHERE key = 'pause') FROM commands",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((status.as_str(), pause.as_str()), ("done", "0"));
    let state: String = db
        .query_row("SELECT state FROM items WHERE id = 'demo/3b'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "draft");
}

#[test]
fn the_crate_uses_only_sql_both_engines_accept() {
    // data.md R3. The words are searched in the SQL the crate ships: the
    // migration files and the statement text of src/schema.rs.
    let mut sql = String::new();
    for (_, m) in schema::migration_sql() {
        sql.push_str(m);
    }
    sql.push_str(include_str!("schema.rs"));
    let flat = normalize_keep_comments(&sql).to_uppercase();
    for banned in [
        "AUTOINCREMENT",
        "WITHOUT ROWID",
        "WITH RECURSIVE",
        "GENERATED ALWAYS",
        "CREATE TRIGGER",
        "CREATE VIEW",
        "CREATE VIRTUAL",
        "ATTACH DATABASE",
        "NULLS FIRST",
        "NULLS LAST",
        "BEGIN CONCURRENT",
        " LAG(",
        " LEAD(",
        " OVER (",
    ] {
        assert!(!flat.contains(banned), "the crate's SQL uses {banned}");
    }
    // No partial index: no CREATE INDEX statement carries a WHERE.
    for stmt in flat.split(';') {
        if stmt.contains("CREATE INDEX") || stmt.contains("CREATE UNIQUE INDEX") {
            assert!(!stmt.contains(" WHERE "), "partial index: {stmt}");
        }
    }
}

fn normalize_keep_comments(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}
