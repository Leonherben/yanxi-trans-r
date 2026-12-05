#!/usr/bin/env bash
set -euo pipefail

# Build a compact, read-only indexed SQLite offline English-Chinese dictionary
# from MIT-licensed ECDICT (https://github.com/skywind3000/ECDICT).
# Installed to ~/.local/share/yanxi/dict.db (or $XDG_DATA_HOME/yanxi/dict.db).

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
TARGET_DIR="$DATA_HOME/yanxi"
TARGET_DB="$TARGET_DIR/dict.db"
ECDICT_URL="${ECDICT_URL:-https://raw.githubusercontent.com/skywind3000/ECDICT/master/ecdict.csv}"

mkdir -p "$TARGET_DIR"

TMP_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

CSV_PATH="$TMP_DIR/ecdict.csv"
TMP_DB="$TMP_DIR/dict.db"

echo "[Yanxi Dict] Downloading ECDICT from $ECDICT_URL ..."
curl -fL --progress-bar "$ECDICT_URL" -o "$CSV_PATH"

echo "[Yanxi Dict] Building indexed SQLite dictionary ..."
python3 - "$CSV_PATH" "$TMP_DB" <<'PY'
import csv
import re
import sqlite3
import sys

csv_path, db_path = sys.argv[1], sys.argv[2]
word_re = re.compile(r"^[A-Za-z](?:[A-Za-z'-]{0,46}[A-Za-z])?$")

conn = sqlite3.connect(db_path)
conn.execute("PRAGMA journal_mode = OFF;")
conn.execute("PRAGMA synchronous = OFF;")
conn.execute("PRAGMA temp_store = MEMORY;")
conn.execute(
    """
    CREATE TABLE stardict (
        word TEXT PRIMARY KEY,
        phonetic TEXT,
        definition TEXT,
        translation TEXT,
        tag TEXT,
        exchange TEXT
    );
    """
)

batch = []
inserted = 0
with open(csv_path, "r", encoding="utf-8", errors="ignore", newline="") as f:
    reader = csv.DictReader(f)
    for row in reader:
        word = (row.get("word") or "").strip()
        if not word_re.match(word):
            continue
        translation = (row.get("translation") or "").strip()
        if not translation:
            continue
        phonetic = (row.get("phonetic") or "").strip() or None
        definition = (row.get("definition") or "").strip() or None
        tag = (row.get("tag") or "").strip() or None
        exchange = (row.get("exchange") or "").strip() or None
        batch.append((word, phonetic, definition, translation, tag, exchange))
        if len(batch) >= 10000:
            conn.executemany(
                "INSERT OR IGNORE INTO stardict VALUES (?, ?, ?, ?, ?, ?)",
                batch,
            )
            inserted += len(batch)
            batch.clear()

if batch:
    conn.executemany(
        "INSERT OR IGNORE INTO stardict VALUES (?, ?, ?, ?, ?, ?)",
        batch,
    )
    inserted += len(batch)

conn.execute("CREATE INDEX idx_stardict_nocase ON stardict(word COLLATE NOCASE);")
conn.commit()
conn.execute("VACUUM;")
count = conn.execute("SELECT COUNT(*) FROM stardict;").fetchone()[0]
conn.close()
print(f"[Yanxi Dict] Indexed {count} single-word entries.")
PY

mv -f "$TMP_DB" "$TARGET_DB"
chmod 644 "$TARGET_DB"
ls -lh "$TARGET_DB"
echo "[Yanxi Dict] Installed offline dictionary to $TARGET_DB"
