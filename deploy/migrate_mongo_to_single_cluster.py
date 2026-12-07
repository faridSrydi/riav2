#!/usr/bin/env python3
"""
Non-destructive MongoDB consolidation tool for RIA V2.

Copies the 5 legacy Ria Userbot MongoDB Atlas clusters (`bot`, `client`, `expired`,
`utils`, `topcmdbot`) into ONE target MongoDB Atlas cluster (where `ubot` already lives),
preserving database names, collection names, and every document `_id` verbatim.

Safety guarantees:
- 100% READ-ONLY against all source clusters (never modifies or deletes legacy data).
- NEVER drops databases or collections on the target cluster.
- NEVER touches the existing `ubot` database on the target cluster.
- Idempotent upsert by `_id` (`replace_one({"_id": ...}, doc, upsert=True)`), so it can
  be re-run safely before final cutover to sync newly registered clients/EXP.
- Defaults to `--dry-run` (audit counts only). Pass `--execute` to copy documents.

Usage:
    # 1) Set environment variables (never commit credentials to git):
    export MONGO_TARGET_URI="mongodb+srv://<user>:<pass>@cluster0.v8hgjig.mongodb.net/?retryWrites=true&w=majority&appName=Cluster0"
    export MONGO_BOT_SRC="mongodb+srv://..."
    export MONGO_CLIENT_SRC="mongodb+srv://..."
    export MONGO_EXPIRED_SRC="mongodb+srv://..."
    export MONGO_UTILS_SRC="mongodb+srv://..."
    export MONGO_TOPCMD_SRC="mongodb+srv://..."

    # 2) Dry-run audit (read-only, counts documents in source vs target):
    python3 deploy/migrate_mongo_to_single_cluster.py --dry-run

    # 3) Execute non-destructive copy (upsert by _id):
    python3 deploy/migrate_mongo_to_single_cluster.py --execute
"""

from __future__ import annotations

import argparse
import os
import sys
from typing import Dict, List, Tuple

try:
    from pymongo import MongoClient, ReplaceOne
except ImportError:
    print("ERROR: pymongo belum terinstall. Jalankan: pip install 'pymongo[srv]'")
    sys.exit(1)

# Mapping: (env_var_name, logical_db_name)
SOURCE_CLUSTERS: List[Tuple[str, str]] = [
    ("MONGO_BOT_SRC", "bot"),
    ("MONGO_CLIENT_SRC", "client"),
    ("MONGO_EXPIRED_SRC", "expired"),
    ("MONGO_UTILS_SRC", "utils"),
    ("MONGO_TOPCMD_SRC", "topcmdbot"),
]

BATCH_SIZE = 500


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Non-destructive MongoDB consolidation from 5 legacy Ria clusters into 1 target cluster."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--dry-run",
        action="store_true",
        default=True,
        help="Read-only audit: tampilkan jumlah dokumen sumber vs target tanpa menulis data (default).",
    )
    mode.add_argument(
        "--execute",
        action="store_true",
        help="Salin dokumen secara non-destruktif (upsert by _id) ke cluster target.",
    )
    parser.add_argument(
        "--only",
        nargs="+",
        choices=[db for _, db in SOURCE_CLUSTERS],
        help="Opsional: batasi hanya database tertentu (contoh: --only client expired).",
    )
    return parser.parse_args()


def require_env(name: str) -> str:
    val = os.getenv(name, "").strip()
    if not val:
        print(f"ERROR: Environment variable {name} belum diisi.")
        sys.exit(2)
    return val


def migrate_db(
    src_client: MongoClient,
    dst_client: MongoClient,
    db_name: str,
    execute: bool,
) -> Dict[str, int]:
    src_db = src_client[db_name]
    dst_db = dst_client[db_name]
    colls = sorted(c for c in src_db.list_collection_names() if not c.startswith("system."))
    totals = {"collections": len(colls), "src_docs": 0, "dst_before": 0, "upserted_or_matched": 0}

    print(f"\n=== Database: {db_name} ({len(colls)} collections) ===")
    for cname in colls:
        src_c = src_db[cname]
        dst_c = dst_db[cname]
        src_count = src_c.count_documents({})
        dst_before = dst_c.count_documents({})
        totals["src_docs"] += src_count
        totals["dst_before"] += dst_before

        if not execute:
            print(f"  [DRY-RUN] {db_name}.{cname:<30} src={src_count:<6} dst_now={dst_before}")
            continue

        ops: List[ReplaceOne] = []
        processed = 0
        for doc in src_c.find({}):
            if "_id" not in doc:
                continue
            ops.append(ReplaceOne({"_id": doc["_id"]}, doc, upsert=True))
            if len(ops) >= BATCH_SIZE:
                dst_c.bulk_write(ops, ordered=False)
                processed += len(ops)
                ops.clear()
        if ops:
            dst_c.bulk_write(ops, ordered=False)
            processed += len(ops)

        dst_after = dst_c.count_documents({})
        totals["upserted_or_matched"] += processed
        print(
            f"  [COPIED ] {db_name}.{cname:<30} src={src_count:<6} "
            f"dst_before={dst_before:<6} dst_after={dst_after}"
        )

    return totals


def main() -> None:
    args = parse_args()
    execute = bool(args.execute)

    target_uri = require_env("MONGO_TARGET_URI")
    dst_client = MongoClient(target_uri, serverSelectionTimeoutMS=15000)
    dst_client.admin.command("ping")
    print(f"[OK] Terhubung ke target cluster (mode: {'EXECUTE' if execute else 'DRY-RUN'})")

    # Audit existing `ubot` database on target cluster (never modified!)
    ubot_colls = [c for c in dst_client["ubot"].list_collection_names() if not c.startswith("system.")]
    ubot_total = sum(dst_client["ubot"][c].count_documents({}) for c in ubot_colls)
    print(f"[INFO] Database eksisting `ubot` di target: {len(ubot_colls)} collections, {ubot_total} docs (TIDAK disentuh).")

    selected = set(args.only) if args.only else {db for _, db in SOURCE_CLUSTERS}
    grand_src = 0
    grand_copied = 0

    for env_key, db_name in SOURCE_CLUSTERS:
        if db_name not in selected:
            continue
        src_uri = require_env(env_key)
        src_client = MongoClient(src_uri, serverSelectionTimeoutMS=15000)
        src_client.admin.command("ping")
        try:
            res = migrate_db(src_client, dst_client, db_name, execute=execute)
            grand_src += res["src_docs"]
            grand_copied += res["upserted_or_matched"]
        finally:
            src_client.close()

    dst_client.close()
    print("\n============================================================")
    if execute:
        print(f"SELESAI: {grand_copied}/{grand_src} dokumen berhasil di-upsert ke cluster target.")
        print("Cluster sumber TIDAK diubah & TIDAK dihapus (aman untuk rollback).")
    else:
        print(f"DRY-RUN SELESAI: Total {grand_src} dokumen siap disalin dari cluster sumber.")
        print("Jalankan ulang dengan `--execute` untuk menyalin data secara non-destruktif.")


if __name__ == "__main__":
    main()
