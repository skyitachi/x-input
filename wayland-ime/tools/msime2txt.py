#!/usr/bin/env python3
"""从本地 msime 拼音词库（SQLite）导出 xime 构建用的候选词频表。

msime 的 msime-pinyin.db 按「音节数 + 首字母」拆成 184 张 tbl_* 表，字段为：
  key     音节用 ' 分隔的拼音串（ben'ji）
  value   词形（本机）
  weight  排序权重（整数，越大越靠前）

本脚本只做格式过滤与去重，写到 .cache/dict/msime_pinyin.txt（每行：
音节键<TAB>词形<TAB>权重），由 tools/mkdict.py 作为补充词源读取。
是否收录、词频映射和同键候选上限仍由 mkdict.py 决定。

用法:
  python3 tools/msime2txt.py [--db PATH] [--out PATH]

默认读取 $XDG_DATA_HOME/msime-client/resources/msime-pinyin.db
（可用 --db 或环境变量 MSIME_PINYIN_DB 覆盖）。
"""

import argparse
import os
import re
import sqlite3
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, ".cache", "dict")
OUT = os.path.join(CACHE, "msime_pinyin.txt")
DEFAULT_DB = os.path.join(
    os.environ.get("XDG_DATA_HOME", os.path.expanduser("~/.local/share")),
    "msime-client", "resources", "msime-pinyin.db",
)


def is_han(ch):
    o = ord(ch)
    return 0x3400 <= o <= 0x4DBF or 0x4E00 <= o <= 0x9FFF or 0xF900 <= o <= 0xFAFF


def export(db_path):
    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    tables = [r[0] for r in con.execute(
        "select name from sqlite_master where type='table' and name like 'tbl_%'")]
    best = {}
    read = 0
    for table in tables:
        for key, value, weight in con.execute(
                f'select key, value, weight from "{table}"'):
            read += 1
            if not key or not value or not weight or weight <= 0:
                continue
            syls = [s.strip().lower() for s in key.split("'")]
            L = len(value)
            if not (2 <= L <= 6) or len(syls) != L:
                continue
            if not all(re.fullmatch(r"[a-z]{1,6}", s) for s in syls):
                continue
            if not all(is_han(c) for c in value):
                continue
            ident = ("'".join(syls), value)
            old = best.get(ident)
            if old is None or weight > old:
                best[ident] = int(weight)
    return read, best


def main():
    ap = argparse.ArgumentParser(description="导出 msime 拼音词库供 mkdict.py 使用")
    ap.add_argument("--db", default=os.environ.get("MSIME_PINYIN_DB") or DEFAULT_DB)
    ap.add_argument("--out", default=OUT)
    args = ap.parse_args()
    if not os.path.exists(args.db):
        sys.exit(f"找不到 msime 词库：{args.db}（用 --db 或 MSIME_PINYIN_DB 指定）")

    read, best = export(args.db)
    os.makedirs(os.path.dirname(args.out) or ".", exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        for (key, word), weight in sorted(best.items()):
            f.write(f"{key}\t{word}\t{weight}\n")
    words = len({word for _, word in best})
    print(f"导出 {args.out}")
    print(f"  读入 {read} 行  保留 {len(best)} 条  唯一词形 {words}"
          f"  过滤 {read - len(best)} 行")


if __name__ == "__main__":
    main()
