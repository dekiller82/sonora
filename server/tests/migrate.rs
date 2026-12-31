//! A new version that changes the database and then cannot start must leave a server that works.
#![cfg(target_os = "linux")]

use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn going_back_restores_the_database() {
    let dir = std::env::temp_dir().join(format!("sonora-go-back-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let old = sonora_update::work_dir(&dir.join("bin")).join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(dir.join("data")).unwrap();
    // The last version only tells that it ran.
    let program = "#!/bin/sh\necho \"$SONORA_UPDATE_FAILED\" > \"$(dirname \"$0\")/ran\"\n";
    std::fs::write(old.join("sonora"), program).unwrap();
    std::fs::set_permissions(old.join("sonora"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_sonora-server"), dir.join("bin/sonora")).unwrap();

    let db = dir.join("data/sonora.db");
    let c = Connection::open(&db).unwrap();
    c.execute_batch(include_str!("schema-0.1.0.sql")).unwrap();
    c.execute("INSERT INTO settings VALUES('name','Attic')", []).unwrap();
    drop(c);
    std::fs::write(dir.join("data/server.key"), "damaged").unwrap(); // read after the database is updated

    let status = Command::new(dir.join("bin/sonora"))
        .args(["--data", dir.join("data").to_str().unwrap(), "--listen", "127.0.0.1:0"])
        .env("SONORA_UPDATED", dir.join("bin/sonora"))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(dir.join("bin/ran")).unwrap().trim(), env!("CARGO_PKG_VERSION"));
    assert!(dir.join("data/before-migration.db").exists());
    let c = Connection::open(&db).unwrap();
    let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM sqlite_master WHERE name='migrations'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM sqlite_master WHERE name='waveforms'"), 1);
    assert_eq!(count("SELECT COUNT(*) FROM settings WHERE v='Attic'"), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
