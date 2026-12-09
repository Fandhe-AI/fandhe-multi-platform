"""`xcrun devicectl list devices --json-output` から、使える iOS 実機を選ぶ。

使い方: python3 devicectl-devices.py <JSON のパス> [<指定値>]
- 候補: platform が iOS・reality が physical（シミュレーターを除く）・ペアリング済み・tunnelState が unavailable 以外
- 指定値: CoreDevice の識別子（identifier）か、Finder・Xcode の UDID（hardwareProperties.udid）。大文字小文字は問わない
- 出力: 1 行 1 台 "<0: connected / 1: それ以外>\t<identifier>\t<UDID>\t<機種名 (productType)>"。connected を先に並べる
- UDID の列は xcodebuild -destination に渡す値。UDID が無い実機は identifier（空の列を作らない。bash の read がタブを畳むため）
"""

import json
import sys

with open(sys.argv[1]) as f:
    data = json.load(f)
wanted = sys.argv[2].upper() if len(sys.argv) > 2 else ""

rows = []
for device in data.get("result", {}).get("devices", []):
    hw = device.get("hardwareProperties", {}) or {}
    conn = device.get("connectionProperties", {}) or {}
    tunnel_state = conn.get("tunnelState") or "unavailable"
    identifier = device.get("identifier") or ""
    udid = hw.get("udid") or ""
    if (
        hw.get("platform") != "iOS"
        or hw.get("reality") != "physical"
        or conn.get("pairingState") != "paired"
        or tunnel_state == "unavailable"
        or not identifier
    ):
        continue
    if wanted and wanted not in (identifier.upper(), udid.upper()):
        continue
    model = f"{hw.get('marketingName') or 'unknown'} ({hw.get('productType') or 'unknown'})"
    rows.append((0 if tunnel_state == "connected" else 1, identifier, udid or identifier, model))

for row in sorted(rows, key=lambda r: r[0]):
    print("\t".join(str(v) for v in row))
