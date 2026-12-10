#!/usr/bin/env python3
"""由資料 manifest 產生 `hachitype.iss` 的 `[Files]` 資料區塊。

只產生 `{#PayloadDir}\\data` 底下的隨附檔；程式、授權文件與 `dontcopy`
的停止輔助行程仍留在 `hachitype.iss` 手寫，因為它們不來自資料 manifest。

用法：
    uv run --no-project installer/gen_files.py <manifest.json> [--write] [--check]

`--write` 就地更新 `installer/hachitype.iss` 的標記區塊；`--check` 只比對， drift
時以 1 結束。`check-payload.py` 也用同一個 renderer 當 drift detector。
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter
from pathlib import Path, PureWindowsPath

PAYLOAD_VAR = "{#PayloadDir}"
DATA_DEST = "{commonappdata}\\hachitype"

BEGIN_MARKER = "; BEGIN GENERATED DATA FILES"
END_MARKER = "; END GENERATED DATA FILES"


def render(manifest: dict, newline: str = "\n") -> str:
    """回傳 `[Files]` 資料區塊的完整文字，含結尾換行。"""
    entries: list[tuple[str, str]] = [
        ("manifest.json", "data"),
    ]
    for file in manifest.get("files", []):
        if file.get("shipped"):
            entries.append((file["path"].replace("/", "\\"), None))

    lines = [
        BEGIN_MARKER,
        "; 由 installer/gen_files.py 從 data/manifest.json 產生，勿手改。",
    ]
    for relative, dest in entries:
        if dest is None:
            dest = PureWindowsPath("data") / relative
            dest = str(dest.parent)
        source = PureWindowsPath(PAYLOAD_VAR) / "data" / relative
        destination = PureWindowsPath(DATA_DEST) / dest
        lines.append(
            f'Source: "{source}"; DestDir: "{destination}"; Flags: ignoreversion'
        )
    lines.append(END_MARKER)
    return newline.join(lines) + newline


def replace_block(iss_text: str, block: str) -> str:
    """把 `hachitype.iss` 的產生區塊換成 `block`。"""
    begin = iss_text.index(BEGIN_MARKER)
    end = iss_text.index(END_MARKER, begin) + len(END_MARKER)
    after = iss_text[end:]
    if after.startswith("\r\n"):
        after = after[2:]
    elif after.startswith("\n"):
        after = after[1:]
    return iss_text[:begin] + block + after


def newline_of(text: str) -> str:
    """沿用 `hachitype.iss` 的換行風格，避免 Windows 腳本出現混合行尾。"""
    return "\r\n" if "\r\n" in text else "\n"


def read_iss(path: Path) -> str:
    """讀 `hachitype.iss`，保留行尾與 BOM 的處理交給呼叫端。"""
    with path.open(encoding="utf-8-sig", newline="") as handle:
        return handle.read()


def write_iss(path: Path, text: str) -> None:
    """寫回 `hachitype.iss`，保留 BOM 與原本的換行位元組。"""
    with path.open("w", encoding="utf-8-sig", newline="") as handle:
        handle.write(text)


def block_sources(text: str) -> list[str]:
    """取出產生區塊內的 Source 行；沒有標記時回傳空清單。"""
    try:
        begin = text.index(BEGIN_MARKER)
        end = text.index(END_MARKER, begin)
    except ValueError:
        return []
    return [
        line.strip()
        for line in text[begin:end].splitlines()
        if line.lstrip().startswith("Source:")
    ]


def check_block(iss_text: str, manifest: dict) -> list[str]:
    """比對 `hachitype.iss` 的產生區塊與 manifest；回傳錯誤清單。

    用多重集合比對，不比順序：`[Files]` 的安裝結果與宣告順序無關，CI 提供的
    manifest 也可能用不同順序列出同一批檔案；但重複的 `Source` 行仍會被抓到。
    """
    if not block_sources(iss_text):
        return ["hachitype.iss 缺少產生區塊標記，或區塊內沒有任何 Source 行"]
    expected = Counter(
        line
        for line in render(manifest, newline_of(iss_text)).splitlines()
        if line.startswith("Source:")
    )
    actual = Counter(block_sources(iss_text))
    errors = []
    for line, count in sorted((expected - actual).items()):
        errors.append(f"hachitype.iss 的資料區塊缺少 {count} 行：{line}")
    for line, count in sorted((actual - expected).items()):
        errors.append(f"hachitype.iss 的資料區塊多出 {count} 行：{line}")
    if errors:
        errors.append(
            "執行 installer/gen_files.py <manifest> --write 重新產生資料區塊"
        )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", help="資料 manifest.json")
    parser.add_argument(
        "--iss",
        default=str(Path(__file__).resolve().parent / "hachitype.iss"),
        help="Inno Setup 腳本（預設 installer/hachitype.iss）",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="就地更新 hachitype.iss")
    mode.add_argument("--check", action="store_true", help="只檢查，不寫入")
    args = parser.parse_args()

    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))
    iss = Path(args.iss)
    text = read_iss(iss)

    if args.check:
        errors = check_block(text, manifest)
        for error in errors:
            print(f"錯誤：{error}", file=sys.stderr)
        if errors:
            return 1
        print("hachitype.iss 的 [Files] 資料區塊與 manifest 一致")
        return 0

    if args.write:
        write_iss(iss, replace_block(text, render(manifest, newline_of(text))))
        print(f"已更新 {iss}")
        return 0

    print(render(manifest), end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
