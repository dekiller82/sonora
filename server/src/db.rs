use crate::now_ms;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// The newest form of every table. New tables, indexes and triggers only need to be added there.
const SCHEMA: &str = include_str!("schema.sql");

type Step = (&'static str, fn(&Connection) -> Result<()>);

/// Changes to tables that people already have, oldest first. They run once, before `schema.sql`.
///
/// To add a column, add it at the end of its table in `schema.sql`, because `INSERT` counts columns, and add
/// `("tracks-bpm", |c| add_column(c, "tracks", "bpm", "REAL"))` here. A folder may skip versions, so a step
/// must also work when its table is not there yet. Never rename or remove a step that was in a build people used:
/// a server refuses a folder with steps that it does not know.
const STEPS: &[Step] = &[
    // Version 0.1.0 kept waveforms in another form.
    ("drop-waveforms", |c| Ok(c.execute_batch("DROP TABLE IF EXISTS waveforms")?)),
];

/// Where the database is kept as it was before the last migration.
pub const COPY: &str = "before-migration.db";

/// Adds a column, unless the table has it or will be made with it.
#[allow(dead_code)] // for the next step that needs it
pub fn add_column(c: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let (exists, has): (bool, bool) = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1)), EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
        [table, column],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if exists && !has {
        c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"))?;
    }
    Ok(())
}

/// One SQLite connection behind a lock. Every query here is short, and one connection keeps memory low.
pub struct Db(Mutex<Connection>);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, STEPS)
    }

    fn open_with(path: &Path, steps: &[Step]) -> Result<Self> {
        let mut c = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        // Before anything is written, so a folder of a newer server stays as it is.
        let left = steps_left(&c, steps)?;
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut c, path, left)?;
        c.pragma_update(None, "foreign_keys", true)?;
        Ok(Self(Mutex::new(c)))
    }

    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        self.lock().query_row("SELECT v FROM settings WHERE k=?", [key], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.lock().execute(
            "INSERT INTO settings VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            params![key, value],
        )?;
        Ok(())
    }
}

/// Names of the steps that a database has had, with the version that made them.
fn steps_done(c: &Connection) -> Result<Vec<(String, String)>> {
    let versioned: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='migrations')", [], |r| r.get(0))?;
    if !versioned {
        return Ok(vec![]); // new, from 0.1.0, or from a test build
    }
    let mut q = c.prepare("SELECT name,version FROM migrations ORDER BY at DESC, rowid DESC")?;
    Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
}

fn unknown<'a>(done: &'a [(String, String)], steps: &[Step]) -> Option<&'a (String, String)> {
    done.iter().find(|d| steps.iter().all(|s| s.0 != d.0))
}

/// Whether a newer server has changed this database.
pub fn newer(c: &Connection) -> Result<bool> {
    Ok(unknown(&steps_done(c)?, STEPS).is_some())
}

/// The steps that this database still needs. Fails when a newer server has changed it.
fn steps_left<'a>(c: &Connection, steps: &'a [Step]) -> Result<Vec<&'a Step>> {
    let done = steps_done(c)?;
    if let Some((name, version)) = unknown(&done, steps) {
        bail!(
            "the data folder was changed by a newer Sonora server ({version}, change \"{name}\"), and this is Sonora {}. Nothing was changed. Install that version or a newer one.",
            env!("CARGO_PKG_VERSION")
        );
    }
    Ok(steps.iter().filter(|s| done.iter().all(|d| s.0 != d.0)).collect())
}

/// Brings the tables up to date: everything or, when something fails, nothing.
fn migrate(c: &mut Connection, path: &Path, left: Vec<&Step>) -> Result<()> {
    let new: bool = c.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_master)", [], |r| r.get(0))?;
    let change = !new && !left.is_empty();
    let copy = path.with_file_name(COPY);
    if change {
        tracing::info!("updating the database, with a copy of the old one in {}", copy.display());
        save_copy(c, &copy).context("the database could not be copied before updating it, so nothing was changed")?;
    }
    // A step may replace a table that others refer to. This cannot be switched inside a transaction.
    c.pragma_update(None, "foreign_keys", false)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if change {
        for (name, step) in &left {
            step(&tx).with_context(|| format!("the database could not be updated ({name}), so nothing was changed"))?;
        }
    }
    tx.execute_batch(SCHEMA)?;
    for (name, _) in &left {
        tx.execute("INSERT INTO migrations VALUES(?,?,?)", params![name, env!("CARGO_PKG_VERSION"), now_ms()])?;
    }
    if change {
        let broken = tx.prepare("PRAGMA foreign_key_check")?.exists([])?;
        ensure!(!broken, "the updated database does not add up, so nothing was changed");
    }
    tx.commit()?;
    if change {
        *UNDO.lock().unwrap() = Some((path.into(), copy));
    }
    Ok(())
}

/// Writes a complete copy. An earlier copy stays until the new one is finished.
pub fn save_copy(c: &Connection, to: &Path) -> Result<()> {
    let tmp = to.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let made = c.execute("VACUUM INTO ?", [tmp.to_string_lossy()]).map_err(anyhow::Error::from);
    let kept = made.and_then(|_| {
        std::fs::File::options().write(true).open(&tmp)?.sync_all()?;
        Ok(std::fs::rename(&tmp, to)?)
    });
    kept.inspect_err(|_| drop(std::fs::remove_file(&tmp)))
}

/// The database that this program migrated, and its copy from before.
static UNDO: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

/// Call once the server runs. From then on people change the database, so the copy must not replace it.
pub fn keep_migration() {
    UNDO.lock().unwrap().take();
}

/// Puts back the database from before the migration, for when the last version has to run again.
pub fn undo_migration() -> Result<()> {
    if let Some((path, copy)) = UNDO.lock().unwrap().take() {
        // Through SQLite and not as files, because other threads may still have the database open.
        let from = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut to = Connection::open(path)?;
        to.busy_timeout(std::time::Duration::from_secs(5))?;
        rusqlite::backup::Backup::new(&from, &mut to)?.run_to_completion(1000, std::time::Duration::ZERO, None)?;
    }
    Ok(())
}

/// Each change to a track takes the next revision, so clients can fetch only what changed.
pub fn next_rev(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row(
        "INSERT INTO settings VALUES('rev','1') ON CONFLICT(k) DO UPDATE SET v=CAST(v AS INTEGER)+1 RETURNING CAST(v AS INTEGER)",
        [],
        |r| r.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const V0_1_0: &str = include_str!("../tests/schema-0.1.0.sql");

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("sonora-db-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn db(&self) -> PathBuf {
            self.0.join("sonora.db")
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Every table with its columns in order, and all indexes and triggers.
    fn shape(c: &Connection) -> Vec<String> {
        c.prepare(
            "SELECT m.type||' '||m.name||' '||COALESCE((SELECT group_concat(p.name||' '||p.type||' '||p.\"notnull\"||' '||COALESCE(p.dflt_value,'')||' '||p.pk) FROM pragma_table_info(m.name) p),'')
             FROM sqlite_master m WHERE m.name NOT LIKE 'sqlite_%' ORDER BY 1",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn fill(c: &Connection) {
        c.execute_batch(
            "INSERT INTO settings VALUES('rev','7');
             INSERT INTO users(id,name,pass,created) VALUES(1,'listener','x',1);
             INSERT INTO sessions VALUES('hash',1,'phone',1,1);
             INSERT INTO libraries VALUES(1,'Music','/music','music');
             INSERT INTO tracks VALUES('t',1,'a.flac',1,1,'a','b','c','d',1,1,2000,'',1000,'flac',44100,16,2,900,1,NULL,NULL,NULL,'[]','',1,0,7);
             INSERT INTO likes VALUES(1,'t',5);",
        )
        .unwrap();
    }

    fn likes(c: &Connection) -> i64 {
        c.query_row("SELECT COUNT(*) FROM likes l JOIN tracks t ON t.id=l.track_id WHERE l.at=5", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn old_folders_end_up_like_new_ones() {
        let (new, old, test) = (Folder::new("new"), Folder::new("old"), Folder::new("test-build"));
        let want = shape(&Db::open(&new.db()).unwrap().lock());
        assert!(!new.0.join(COPY).exists(), "a new database needs no copy");

        // Release 0.1.0, and a build from between releases, which has the newer tables but no list of steps.
        for (f, schema) in [(&old, V0_1_0.to_owned()), (&test, format!("{V0_1_0};{SCHEMA};DROP TABLE migrations"))] {
            let c = Connection::open(f.db()).unwrap();
            c.execute_batch(&schema).unwrap();
            fill(&c);
            drop(c);
            let db = Db::open(&f.db()).unwrap();
            assert_eq!(shape(&db.lock()), want, "a step is missing, or a new column is not the last one in schema.sql");
            assert_eq!(likes(&db.lock()), 1);
            assert_eq!(likes(&Connection::open(f.0.join(COPY)).unwrap()), 1);
            drop(db);
            // The next start has nothing to do.
            std::fs::remove_file(f.0.join(COPY)).unwrap();
            Db::open(&f.db()).unwrap();
            assert!(!f.0.join(COPY).exists());
        }
    }

    #[test]
    fn a_failed_step_changes_nothing() {
        let f = Folder::new("failed");
        fill(&Db::open(&f.db()).unwrap().lock());
        let before = shape(&Connection::open(f.db()).unwrap());
        let good: Step = ("good", |c| add_column(c, "tracks", "bpm", "REAL"));
        let steps = |last: Step| [STEPS, &[good, last]].concat();

        assert!(Db::open_with(&f.db(), &steps(("bad", |c| Ok(c.execute_batch("SELECT nothing")?)))).is_err());
        // Foreign keys are not enforced during a step, so a loose end has to be found afterwards.
        assert!(Db::open_with(&f.db(), &steps(("loose", |c| Ok(c.execute_batch("DELETE FROM tracks")?)))).is_err());
        let c = Connection::open(f.db()).unwrap();
        assert_eq!((shape(&c), likes(&c)), (before, 1));
        drop(c);

        // Running a step again, or on a folder without the table, does no harm.
        let db = Db::open_with(&f.db(), &steps(("fine", |c| add_column(c, "tracks", "bpm", "REAL").and(add_column(c, "later", "x", "REAL"))))).unwrap();
        assert!(shape(&db.lock()).iter().any(|s| s.starts_with("table tracks") && s.ends_with("bpm REAL 0  0")));
        assert!(db.lock().execute("INSERT INTO likes VALUES(1,'unknown',1)", []).is_err(), "foreign keys are off");
        drop(db);

        // This version does not know those steps.
        let bytes = std::fs::read(f.db()).unwrap();
        let e = Db::open(&f.db()).err().unwrap().to_string();
        assert!(e.contains("newer Sonora server"), "{e}");
        assert!(std::fs::read(f.db()).unwrap() == bytes);
    }
}
