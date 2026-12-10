use super::*;
use rusqlite::{Connection, StatementStatus};

const SIGNAL: &str = r#"{"kind":"on_event","source":{"adapter_id":"events","capability_id":"signal"},"schema_id":"arcs.task.signal.v1"}"#;
const TIMER: &str = r#"{"kind":"at_time","unix_ms":999}"#;

fn fixture(count: i64) -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE runtime_jobs(sequence INTEGER PRIMARY KEY,route_id TEXT,input_version TEXT,state TEXT);
        CREATE INDEX runtime_pending ON runtime_jobs(state,sequence);").unwrap();
    initialize(&db).unwrap();
    db.execute("WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM ids WHERE i<?1)
        INSERT INTO runtime_jobs(sequence,route_id,input_version,state) SELECT i*2,'route','input-'||i,
            CASE i%5 WHEN 0 THEN 'cancelled' WHEN 3 THEN 'ready_for_review' ELSE 'pending' END FROM ids",
        [count]).unwrap();
    db.execute("INSERT INTO runtime_job_schedules(sequence,revision,activation_json,accepted_at,event_adapter,event_cursor,released_at)
        SELECT sequence,0,?1,0,'events',0,1 FROM runtime_jobs", [SIGNAL]).unwrap();
    db.execute("INSERT INTO runtime_job_schedules(sequence,revision,activation_json,accepted_at,event_adapter,event_cursor,not_before)
        SELECT sequence,1,CASE sequence%10 WHEN 2 THEN ?2 ELSE ?1 END,0,
            CASE WHEN sequence%10!=2 THEN 'events' END,7,CASE WHEN sequence%10=2 THEN 999 END
        FROM runtime_jobs WHERE sequence%10!=6", [SIGNAL, TIMER]).unwrap();
    db
}

fn sample(db: &Connection, sql: &str) -> (Option<(u64, u32, u64)>, i32, i32) {
    let mut statement = db.prepare(sql).unwrap();
    let wait = statement
        .query_row([], read)
        .optional()
        .unwrap()
        .map(|w| w.decode().unwrap())
        .map(|w| (w.sequence, w.revision, w.event_cursor));
    (
        wait,
        statement.get_status(StatementStatus::VmStep),
        statement.get_status(StatementStatus::Sort),
    )
}

fn query_plan(db: &Connection, sql: &str) -> Vec<String> {
    db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map([], |row| row.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn previous_query() -> String {
    format!("{SELECT} WHERE s.released_at IS NULL AND s.event_adapter IS NOT NULL AND j.state='pending'
        ORDER BY (j.sequence<=(SELECT cursor FROM runtime_scheduler WHERE singleton=1)),j.sequence LIMIT 1")
}

#[test]
fn round_robin_event_lookup_seeks_past_the_cursor_and_wraps_without_sorting() {
    let old = previous_query();
    let current = NEXT_EVENT_WAIT.as_str();
    for count in [256, 16_384] {
        let db = fixture(count);
        for cursor in [0, count + 1, count * 2, count * 2 + 1] {
            db.execute("UPDATE runtime_scheduler SET cursor=?1", [cursor])
                .unwrap();
            let (prior, old_steps, old_sorts) = sample(&db, &old);
            let (found, steps, sorts) = sample(&db, current);
            let eligible = (1..=count)
                .filter(|i| matches!(i % 5, 2 | 4))
                .map(|i| i * 2);
            let expected = eligible
                .clone()
                .find(|sequence| *sequence > cursor)
                .or_else(|| eligible.into_iter().next())
                .unwrap();
            assert_eq!(found, Some((expected as u64, 1, 7)));
            assert_eq!(found, prior);
            assert_eq!((sorts, old_sorts), (0, 1));
            assert!(steps < old_steps / 4, "{steps} vs {old_steps} VM steps");
            eprintln!("{count} jobs, cursor {cursor}, SQLite VM steps {old_steps} -> {steps}");
        }
        let plan = query_plan(&db, current);
        assert_eq!(
            plan.iter()
                .filter(|line| line.contains("SEARCH runtime_jobs USING")
                    && line.contains("runtime_pending_event"))
                .count(),
            2,
            "{plan:#?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("TEMP B-TREE")),
            "{plan:#?}"
        );

        // Even obsolete, unreleased schedules on terminal rows must not create real work.
        db.execute(
            "UPDATE runtime_jobs SET state='cancelled' WHERE state='pending'",
            [],
        )
        .unwrap();
        let (found, steps, sorts) = sample(&db, current);
        assert!(found.is_none());
        assert_eq!(sorts, 0);
        assert!(steps < 100, "empty pending index took {steps} VM steps");
    }
}

#[test]
fn event_lookup_skips_sparse_pending_jobs_or_sparse_open_events() {
    let old = previous_query();
    let current = NEXT_EVENT_WAIT.as_str();
    for count in [256, 16_384] {
        let db = fixture(count);
        // Keep the old revisions' valid event payload and make every job an open, cancelled wait.
        db.execute_batch(
            "DELETE FROM runtime_job_schedules WHERE revision=1;
            UPDATE runtime_job_schedules SET released_at=NULL;
            UPDATE runtime_jobs SET state='cancelled';",
        )
        .unwrap();
        let first = 2;
        let last = 2 * count;
        let check = |case: &str, expected: Option<i64>| {
            for cursor in [0, count, last] {
                db.execute("UPDATE runtime_scheduler SET cursor=?1", [cursor])
                    .unwrap();
                let (prior, old_steps, _) = sample(&db, &old);
                let (found, steps, sorts) = sample(&db, current);
                assert_eq!(found, expected.map(|n| (n as u64, 0, 0)));
                assert_eq!(found, prior);
                assert_eq!(sorts, 0);
                assert!(steps < 100, "{case}, cursor {cursor}: {steps} VM steps");
                eprintln!(
                    "{count} jobs, {case}, cursor {cursor}, SQLite VM steps {old_steps} -> {steps}"
                );
            }
        };
        let add_timer = |seq| {
            db.execute(
                "UPDATE runtime_jobs SET state='pending' WHERE sequence=?1",
                [seq],
            )
            .unwrap();
            db.execute("UPDATE runtime_job_schedules SET event_adapter=NULL,activation_json=?2,not_before=999 WHERE sequence=?1", params![seq,TIMER]).unwrap();
        };
        let open_event = |seq| {
            db.execute("UPDATE runtime_job_schedules SET event_adapter='events',activation_json=?2,not_before=NULL WHERE sequence=?1", params![seq,SIGNAL]).unwrap();
        };
        add_timer(last);
        check("one pending timer", None);
        add_timer(first);
        check("pending timers at both ends", None);
        open_event(last);
        check("one pending event at the end", Some(last));

        db.execute("UPDATE runtime_jobs SET state=CASE WHEN sequence IN (?1,?2) THEN 'cancelled' ELSE 'pending' END", params![first,last]).unwrap();
        db.execute("UPDATE runtime_job_schedules SET event_adapter=NULL,activation_json=?3,not_before=999 WHERE sequence NOT IN (?1,?2)", params![first,last,TIMER]).unwrap();
        open_event(first);
        check("two terminal events among timers", None);
        db.execute(
            "UPDATE runtime_jobs SET state='pending' WHERE sequence=?1",
            [first],
        )
        .unwrap();
        check("one pending event at the start", Some(first));

        db.execute("UPDATE runtime_job_schedules SET event_adapter='events',activation_json=?1,not_before=NULL WHERE sequence%4=2", [SIGNAL]).unwrap();
        db.execute("UPDATE runtime_job_schedules SET event_adapter=NULL,activation_json=?1,not_before=999 WHERE sequence%4=0", [TIMER]).unwrap();
        db.execute("UPDATE runtime_jobs SET state=CASE WHEN sequence%4=0 THEN 'pending' ELSE 'cancelled' END", []).unwrap();
        check("alternating pending timers and terminal events", None);
    }
}

#[test]
fn waiting_input_adapters_visit_only_live_event_waits() {
    fn measure(db: &Connection, sql: &str) -> (Vec<String>, i32) {
        let mut stmt = db.prepare(sql).unwrap();
        let mut adapters: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        adapters.sort();
        (adapters, stmt.get_status(StatementStatus::VmStep))
    }
    let old = "SELECT DISTINCT s.event_adapter FROM runtime_job_schedules s JOIN runtime_jobs j ON j.sequence=s.sequence
        WHERE s.released_at IS NULL AND s.event_adapter IS NOT NULL AND j.state='pending'";
    let db = fixture(16_384);
    db.execute_batch("DELETE FROM runtime_job_schedules WHERE revision=1;
        UPDATE runtime_job_schedules SET released_at=NULL;
        UPDATE runtime_job_schedules SET event_adapter=NULL,not_before=999 WHERE sequence%4=0;
        UPDATE runtime_jobs SET state=CASE WHEN sequence%4=0 OR sequence IN (2,6,10) THEN 'pending' ELSE 'cancelled' END;
        UPDATE runtime_job_schedules SET event_adapter='other' WHERE sequence=10;").unwrap();
    let plan = query_plan(&db, WAITING_INPUT_ADAPTERS);
    assert!(
        plan[0].contains("SCAN j USING") && plan[0].contains("runtime_pending_event"),
        "{plan:#?}"
    );
    assert!(
        plan[1].contains("SEARCH s USING") && plan[1].contains("sequence=?"),
        "{plan:#?}"
    );
    let (prior, old_steps) = measure(&db, old);
    let (found, steps) = measure(&db, WAITING_INPUT_ADAPTERS);
    assert_eq!(found, prior);
    assert_eq!(found, ["events", "other"]);
    eprintln!("input adapters, VM steps {old_steps} -> {steps}");
    assert!(steps < 200, "{steps} VM steps");
}

#[test]
fn legacy_event_wait_index_upgrades_atomically_and_survives_reopen() {
    let path = std::env::temp_dir().join(format!(
        "arcs-event-index-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE runtime_jobs(sequence INTEGER PRIMARY KEY,route_id TEXT,input_version TEXT,state TEXT);
        CREATE INDEX runtime_pending ON runtime_jobs(state,sequence);
        INSERT INTO runtime_jobs VALUES(1,'route','one','pending'),(2,'route','two','cancelled'),(3,'route','three','pending'),(4,'route','four','pending');
        CREATE TABLE runtime_job_schedules(sequence INTEGER PRIMARY KEY,activation_json TEXT,accepted_at INTEGER,not_before INTEGER,event_adapter TEXT,event_cursor INTEGER,released_at INTEGER,wake_event_version TEXT);
        CREATE TABLE runtime_scheduler(singleton INTEGER PRIMARY KEY,cursor INTEGER); INSERT INTO runtime_scheduler VALUES(1,2);
        CREATE TRIGGER reject_backfill BEFORE UPDATE ON runtime_jobs BEGIN SELECT RAISE(ABORT,'injected error'); END;").unwrap();
    db.execute("INSERT INTO runtime_job_schedules VALUES(1,?1,10,NULL,'events',5,NULL,NULL),(2,?1,10,NULL,'events',6,NULL,NULL),
        (3,?2,10,999,NULL,7,NULL,NULL),(4,?1,10,NULL,'events',8,20,'prior-wake')", params![SIGNAL, TIMER]).unwrap();

    assert!(initialize(&db).is_err());
    let columns = |db: &Connection, table: &str, column: &str| -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert!(!columns(&db, "runtime_jobs", "has_open_event"));
    assert!(!columns(&db, "runtime_job_schedules", "revision"));
    db.execute_batch("DROP TRIGGER reject_backfill").unwrap();
    initialize(&db).unwrap();
    let expected_open = |db: &Connection, want: &[i64]| {
        let open = db
            .prepare("SELECT sequence FROM runtime_jobs WHERE has_open_event=1 ORDER BY sequence")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<i64>, _>>()
            .unwrap();
        assert_eq!(open, want);
    };
    expected_open(&db, &[1, 2]);
    assert_eq!(sample(&db, &NEXT_EVENT_WAIT).0, Some((1, 0, 5)));
    drop(db);

    let db = Connection::open(&path).unwrap();
    initialize(&db).unwrap();
    assert_eq!(
        db.total_changes(),
        0,
        "healthy reopen should not rebuild flags"
    );
    expected_open(&db, &[1, 2]);
    db.execute(
        "UPDATE runtime_jobs SET state='pending' WHERE sequence=2",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE runtime_job_schedules SET released_at=30 WHERE sequence=1",
        [],
    )
    .unwrap();
    assert_eq!(sample(&db, &NEXT_EVENT_WAIT).0, Some((2, 0, 6)));
    // Insert another revision after release; deleting its predecessor keeps the flag.
    db.execute("INSERT INTO runtime_job_schedules(sequence,revision,activation_json,accepted_at,event_adapter,event_cursor)
        VALUES(1,1,?1,31,'events',9)", [SIGNAL]).unwrap();
    db.execute(
        "DELETE FROM runtime_job_schedules WHERE sequence=1 AND revision=0",
        [],
    )
    .unwrap();
    expected_open(&db, &[1, 2]);
    assert_eq!(sample(&db, &NEXT_EVENT_WAIT).0, Some((1, 1, 9)));
    db.execute(
        "DELETE FROM runtime_job_schedules WHERE sequence=1 AND revision=1",
        [],
    )
    .unwrap();
    expected_open(&db, &[2]);
    db.execute(
        "UPDATE runtime_jobs SET state='cancelled' WHERE sequence=2",
        [],
    )
    .unwrap();
    assert!(sample(&db, &NEXT_EVENT_WAIT).0.is_none());

    // A replacement schedule table loses its triggers. Rebuild stale flags once, even
    // when the job column and partial index survived. Preserve the saved wake receipt.
    db.execute_batch(
        "DROP TRIGGER runtime_event_update;
        DROP TRIGGER runtime_event_insert;
        CREATE TRIGGER runtime_event_insert AFTER INSERT ON runtime_job_schedules BEGIN
            UPDATE runtime_jobs_previous SET has_open_event=1 WHERE sequence=NEW.sequence; END;
        UPDATE runtime_jobs SET has_open_event=1 WHERE sequence=4;",
    )
    .unwrap();
    initialize(&db).unwrap();
    expected_open(&db, &[2]);
    db.execute("INSERT INTO runtime_job_schedules(sequence,revision,activation_json,accepted_at,event_adapter,event_cursor)
        VALUES(1,2,?1,32,'events',10)", [SIGNAL]).unwrap();
    expected_open(&db, &[1, 2]);
    let wake: String = db
        .query_row(
            "SELECT wake_event_version FROM runtime_job_schedules WHERE sequence=4 AND revision=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wake, "prior-wake");
    drop(db);
    std::fs::remove_file(path).unwrap();
}
