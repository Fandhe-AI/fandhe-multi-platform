"""scripts/ios/lib/provisioning_profile.py の自己チェック（Xcode・実機・キーチェーン不要）。

`security cms -D` は PATH の先頭に置く偽物（ファイルをそのまま出す）で置き換え、復号済みの plist を
.mobileprovision として並べる。

使い方: python3 scripts/ios/tests/provisioning_profile_test.py
"""

import datetime
import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LIB = Path(__file__).resolve().parent.parent / "lib" / "provisioning_profile.py"
sys.path.insert(0, str(LIB.parent))
import provisioning_profile as pp  # noqa: E402

TEAM = "TEAM123456"
BUNDLE = "com.fandhe.iosapp"
UDID = "00008120-000A11112222333C"
NOW = datetime.datetime(2026, 12, 9)


def profile(app_id=f"{TEAM}.{BUNDLE}", team=TEAM, devices=(UDID,), days=30, prefixes=(TEAM,)):
    return {
        "Entitlements": {
            "application-identifier": app_id,
            "com.apple.developer.team-identifier": team,
            "get-task-allow": True,
            "keychain-access-groups": [f"{TEAM}.*"],
        },
        "ApplicationIdentifierPrefix": list(prefixes),
        "ProvisionedDevices": list(devices),
        "ExpirationDate": NOW + datetime.timedelta(days=days),
    }


class EvaluateTest(unittest.TestCase):
    def reason(self, p, bundle=BUNDLE):
        return pp.evaluate(p, bundle, TEAM, UDID.lower(), NOW)[0]

    def test_exact_app_id_passes(self):
        self.assertEqual(self.reason(profile()), "ok")

    def test_unreadable_profile_is_no_bundle_match(self):
        self.assertEqual(self.reason(None), "no-bundle-match")

    def test_other_bundle_id_is_rejected(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.com.example.other")), "no-bundle-match")

    def test_suffix_match_is_rejected(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.other.{BUNDLE}")), "no-bundle-match")

    def test_wildcard_is_rejected(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.*")), "no-bundle-match")

    def test_team_identifier_mismatch(self):
        self.assertEqual(self.reason(profile(team="OTHERTEAM1")), "team-mismatch")

    def test_app_id_prefix_must_be_team(self):
        self.assertEqual(self.reason(profile(app_id=f"OTHERTEAM1.{BUNDLE}")), "team-mismatch")

    def test_device_not_provisioned(self):
        self.assertEqual(self.reason(profile(devices=("OTHER-UDID",))), "device-not-provisioned")

    def test_expired(self):
        self.assertEqual(self.reason(profile(days=-1)), "expired")


class CliTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        self.bin = root / "bin"
        self.bin.mkdir()
        fake = self.bin / "security"
        # `security cms -D -i <path>` の代わりに、復号済みとして置いた plist をそのまま出す。
        fake.write_text('#!/bin/sh\nexec cat "$4"\n')
        fake.chmod(0o755)
        self.dir = root / "profiles"
        self.dir.mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def put(self, name, p):
        # 実時刻で判定するため、期限は今から相対で付け直す。
        p = dict(p)
        delta = p["ExpirationDate"] - NOW
        p["ExpirationDate"] = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None, microsecond=0) + delta
        path = self.dir / f"{name}.mobileprovision"
        path.write_bytes(plistlib.dumps(p))
        return path

    def run_cli(self, *args):
        env = dict(os.environ, PATH=f"{self.bin}{os.pathsep}{os.environ['PATH']}")
        r = subprocess.run(
            [sys.executable, str(LIB), *args], capture_output=True, text=True, env=env
        )
        return r.returncode, r.stdout.strip()

    def select(self, bundle=BUNDLE):
        return self.run_cli("select", bundle, TEAM, UDID, str(self.dir))

    def test_select_picks_latest_expiry(self):
        self.put("old", profile(days=10))
        newer = self.put("new", profile(days=40))
        self.assertEqual(self.select(), (0, str(newer)))

    def test_select_reports_first_common_stage(self):
        self.put("team", profile(team="OTHERTEAM1"))
        self.put("device", profile(devices=("OTHER-UDID",)))
        self.assertEqual(self.select(), (1, "REASON:device-not-provisioned"))

    def test_select_with_no_profiles(self):
        self.assertEqual(self.select(), (1, "REASON:no-bundle-match"))

    def test_check_ok_and_ng(self):
        ok = self.put("ok", profile())
        self.assertEqual(self.run_cli("check", str(ok), BUNDLE, TEAM, UDID), (0, str(ok)))
        ng = self.put("ng", profile(days=-1))
        self.assertEqual(self.run_cli("check", str(ng), BUNDLE, TEAM, UDID), (1, "REASON:expired"))


if __name__ == "__main__":
    unittest.main()
