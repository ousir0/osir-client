"""Write and verify synthetic OSIR data in a disposable runner profile."""
import sqlite3
import sys
from pathlib import Path

mode, raw_database, raw_schema, scenario = sys.argv[1:]
database = Path(raw_database)
fixture = "osir-acceptance-013"
queries = [
    ("select name, settings_config from providers where id=? and app_type='codex'",
     ("Acceptance fixture", '{"model":"fixture-model"}')),
    ("select name, enabled_codex from mcp_servers where id=?", ("Fixture MCP", 1)),
    ("select directory, enabled_codex from skills where id=?", ("fixture-skill", 1)),
]
if mode == "prepare":
    database.parent.mkdir(parents=True, exist_ok=True)
    if scenario == "schema31":
        assert not database.exists()
    with sqlite3.connect(database) as db:
        if scenario == "schema31":
            db.executescript(Path(raw_schema).read_text(encoding="utf-8"))
        # Production 0.1.17 initializes schema 31. The recovery fixture
        # also reports 31 but lacks the OSIR migration markers.
        schema_version = db.execute("pragma user_version").fetchone()
        assert schema_version == (31,), f"Unexpected pre-update schema: {schema_version}"
        marker = db.execute(
            "select 1 from sqlite_master where type='table' and name='osir_model_credentials'"
        ).fetchone()
        assert bool(marker) is (scenario == "ordinary"), "Baseline database does not match the selected upgrade path"
        db.execute(
            "insert into providers (id,app_type,name,settings_config) values (?,'codex',?,?)",
            (fixture, *queries[0][1]),
        )
        db.execute(
            "insert into mcp_servers (id,name,server_config,enabled_codex) values (?,?,'{}',?)",
            (fixture, *queries[1][1]),
        )
        db.execute(
            "insert into skills (id,name,directory,enabled_codex) values (?,'Fixture skill',?,?)",
            (fixture, *queries[2][1]),
        )
        db.commit()
        db.execute("pragma wal_checkpoint(truncate)")
elif mode == "verify":
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as db:
        assert db.execute("pragma quick_check").fetchall() == [("ok",)]
        assert db.execute("pragma user_version").fetchone() == (31,)
        assert db.execute(
            "select count(*) from sqlite_master where type='table' and name='osir_model_credentials'"
        ).fetchone() == (1,)
        if scenario in ("ordinary", "schema31"):
            for query, value in queries:
                assert db.execute(query, (fixture,)).fetchone() == value, query
    if scenario == "schema31":
        for backup in (database.parent / "backups").glob("db_backup_*.db"):
            with sqlite3.connect(backup.as_uri() + "?mode=ro", uri=True) as copy:
                if (copy.execute("pragma quick_check").fetchall() == [("ok",)]
                        and copy.execute("pragma user_version").fetchone() == (31,)
                        and not copy.execute(
                            "select 1 from sqlite_master where name='osir_model_credentials'"
                        ).fetchone()
                        and all(copy.execute(sql, (fixture,)).fetchone() == value
                                for sql, value in queries)):
                    break
        else:
            raise AssertionError("Verified pre-migration backup with all fixture rows is missing")
else:
    raise ValueError("Unknown mode")
