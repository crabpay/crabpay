"""Compare historical address loading with candidate probes on a disposable SQLite file."""
import json
import sqlite3
import statistics
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OLD = """SELECT address FROM payment_addresses WHERE network = 'base'
         AND state IN ('reserved','used') ORDER BY id"""
NEW = """SELECT a.address FROM json_each(?) c CROSS JOIN payment_addresses a
         WHERE a.network = 'base' AND a.address = c.value AND a.state IN ('reserved','used')"""
DUE = """SELECT id FROM payments WHERE network='base' AND status='PENDING'
         AND expires_at <= '2026-12-12' ORDER BY expires_at,id LIMIT 500"""


def median_ms(query):
    query()
    times = []
    for _ in range(5):
        start = time.perf_counter()
        query()
        times.append((time.perf_counter() - start) * 1000)
    return round(statistics.median(times), 3)


def benchmark(db):
    migrations = sorted((ROOT / 'migrations/sqlite').glob('*.sql'))
    for migration in migrations:
        db.executescript(migration.read_text())
    db.execute("PRAGMA foreign_keys=ON")
    db.execute("INSERT INTO merchants (id,name) VALUES ('m','test')")
    # Retain the old covering index for a fair comparison with the old query.
    db.execute("""CREATE INDEX legacy_watch ON payment_addresses(network,id,address)
                  WHERE state IN ('reserved','used')""")
    print('SQLite', sqlite3.sqlite_version, flush=True)
    print('rows,old_load_ms,probe_100_ms,pending_ms', flush=True)
    previous = 0
    for count in (10_000, 100_000, 1_000_000):
        with db:
            db.execute("""WITH RECURSIVE n(i) AS (VALUES(?) UNION ALL SELECT i+1 FROM n WHERE i<?)
                INSERT INTO payment_addresses(id,merchant_id,network,address,state)
                SELECT printf('%08d',i),'m','base',printf('0x%040x',i),
                       CASE WHEN i%1000=0 THEN 'reserved' ELSE 'used' END FROM n""",
                       (previous + 1, count))
            db.execute("""INSERT INTO payments(id,merchant_id,external_id,idempotency_key,
                request_hash,network,asset,amount_base_units,status,receiving_address,checkout_token,expires_at)
                SELECT id,'m',id,id,'hash','base','USDC','1',
                    CASE WHEN state='reserved' THEN 'PENDING' ELSE 'SUCCEEDED' END,
                    address,printf('cs_%032d',id),'2026-01-01T00:00:00.000000+00:00'
                FROM payment_addresses WHERE id > ?""", (f'{previous:08d}',))
        previous = count
        candidates = [f'0x{i:040x}' for i in range(count-9, count+91)]
        def probe():
            return set(db.execute(NEW, (json.dumps(candidates),)))
        assert len(probe()) == 10
        print(count, median_ms(lambda: set(db.execute(OLD))), median_ms(probe),
              median_ms(lambda: list(db.execute(DUE))), sep=',', flush=True)
    for sql, args in [(OLD, ()), (NEW, ('[]',)), (DUE, ())]:
        for row in db.execute('EXPLAIN QUERY PLAN ' + sql, args):
            print(row[-1])


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        connection = sqlite3.connect(Path(directory) / 'bench.db')
        try:
            benchmark(connection)
        finally:
            connection.close()
