"""Restore a disposable baseline backup, upgrade it and check data and constraints."""
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path

MIGRATIONS = sorted((Path(__file__).resolve().parents[1] / "migrations/sqlite").glob("*.sql"))


def upgrade(db):
    db.executescript("BEGIN IMMEDIATE;\n" + "\n".join(p.read_text() for p in MIGRATIONS[1:]) + "\nCOMMIT;")


def check(folder):
    with closing(sqlite3.connect(folder / "original.db")) as original:
        original.execute("PRAGMA foreign_keys=ON")
        original.executescript(MIGRATIONS[0].read_text())
        with original:
            original.execute("INSERT INTO merchants(id,name) VALUES ('m','sample')")
            original.execute("""INSERT INTO merchant_quote_rates
                (merchant_id,currency,network,asset,mode,rate_num,rate_den)
                VALUES ('m','jpy','base','USDC','fixed',1,150)""")
            original.execute("""INSERT INTO receiving_addresses(id,merchant_id,network,address,state)
                VALUES ('a','m','base',printf('0x%040x',1),'reserved')""")
            original.execute("""INSERT INTO payments(id,merchant_id,external_id,idempotency_key,request_hash,
                network,asset,amount_base_units,status,receiving_address,checkout_token,expires_at)
                VALUES ('p','m','order','key','hash','base','USDC','1234567','PENDING',
                    printf('0x%040x',1),printf('cs_%032d',1),'2027-01-01T00:00:00.000000+00:00')""")
            original.execute("""INSERT INTO reconciliation_cases(id,merchant_id,payment_id,reason)
                VALUES ('r','m','p','upgrade test')""")
        with closing(sqlite3.connect(folder / "backup.db")) as backup:
            original.backup(backup)
        with original:
            original.execute("UPDATE asset_rates SET rate_num=2 WHERE network='base'")
        try:
            upgrade(original)
        except sqlite3.IntegrityError as error:
            original.rollback()
            assert "ok = 1" in str(error)
            assert original.execute("SELECT rate_num FROM asset_rates WHERE network='base'").fetchone() == (2,)
        else:
            raise AssertionError("unexpected custom default was discarded")

    with closing(sqlite3.connect(folder / "backup.db")) as backup, closing(sqlite3.connect(folder / "restored.db")) as db:
        backup.backup(db)
        db.execute("PRAGMA foreign_keys=ON")
        upgrade(db)
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
        expected = set("""
            merchants users api_keys payment_addresses payments chain_transfers payment_reviews
            webhook_endpoints outbox_events webhook_deliveries scan_cursors checkout_sessions
            checkout_items idempotency_records user_sessions demo_simulations deployment_mode
            merchant_rates market_rates checkout_tx_checks telegram_settings telegram_deliveries
            rpc_health merchant_receiving_options checkout_branding market_refresh
        """.split())
        tables = {row[0] for row in db.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT GLOB 'sqlite_*'"
        )}
        assert tables == expected, (expected - tables, tables - expected)
        assert db.execute("SELECT currency, status, checked_at FROM market_refresh").fetchall() == []
        assert db.execute("SELECT payment_id FROM payment_reviews WHERE id='r'").fetchone() == ('p',)
        assert db.execute("SELECT asset FROM payments WHERE id='p'").fetchone() == ('USDC',)
        assert db.execute("SELECT rate_den,enabled FROM merchant_rates").fetchall() == [(150, 1)]
        assert db.execute("""SELECT p.amount_base_units, a.state FROM payments p JOIN payment_addresses a
            ON p.network=a.network AND p.receiving_address=a.address""").fetchall() == [("1234567", "reserved")]
        print("SQLite backup, restore, upgrade, custom default protection and foreign keys passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        check(Path(folder))
