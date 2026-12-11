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
sys.dont_write_bytecode = True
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

    def test_wildcard_passes(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.*")), "ok")

    def test_prefix_wildcard_passes(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.com.fandhe.*")), "ok")

    def test_wildcard_without_dot_is_plain_prefix(self):
        # cargo-fandhe と同じく `*` の前は文字列の前方一致で見る。
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.com.fandhe*"), bundle="com.fandheapp"), "ok")

    def test_prefix_wildcard_of_other_domain_is_rejected(self):
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.com.example.*")), "no-bundle-match")

    def test_overridden_bundle_id(self):
        other = "dev.example.fandhe"
        self.assertEqual(self.reason(profile(app_id=f"{TEAM}.{other}"), bundle=other), "ok")
        self.assertEqual(self.reason(profile(), bundle=other), "no-bundle-match")

    def test_team_identifier_mismatch(self):
        self.assertEqual(self.reason(profile(team="OTHERTEAM1")), "team-mismatch")

    def test_app_id_prefix_must_be_team(self):
        self.assertEqual(self.reason(profile(app_id=f"OTHERTEAM1.{BUNDLE}")), "team-mismatch")

    def test_device_not_provisioned(self):
        self.assertEqual(self.reason(profile(devices=("OTHER-UDID",))), "device-not-provisioned")

    def test_expired(self):
        self.assertEqual(self.reason(profile(days=-1)), "expired")


class SigningEntitlementsTest(unittest.TestCase):
    def test_wildcard_is_replaced_with_bundle_id(self):
        ents, problem = pp.signing_entitlements(profile(app_id=f"{TEAM}.*"), BUNDLE, {})
        self.assertIsNone(problem)
        self.assertEqual(ents["application-identifier"], f"{TEAM}.{BUNDLE}")
        # 基本のキーはプロファイルのまま（cargo-fandhe と同じ）。
        self.assertEqual(ents["keychain-access-groups"], [f"{TEAM}.*"])
        self.assertIs(ents["get-task-allow"], True)

    def test_undeclared_keys_are_dropped(self):
        p = profile(app_id=f"{TEAM}.*")
        p["Entitlements"]["com.apple.developer.healthkit"] = True
        p["Entitlements"]["com.apple.developer.associated-domains"] = "*"
        p["Entitlements"]["beta-reports-active"] = True
        wanted = {"com.apple.developer.associated-domains": ["applinks:example.com"]}
        ents, problem = pp.signing_entitlements(p, BUNDLE, wanted)
        self.assertIsNone(problem)
        self.assertEqual(
            ents,
            {
                "application-identifier": f"{TEAM}.{BUNDLE}",
                "com.apple.developer.team-identifier": TEAM,
                "get-task-allow": True,
                "keychain-access-groups": [f"{TEAM}.*"],
                "beta-reports-active": True,
                "com.apple.developer.associated-domains": ["applinks:example.com"],
            },
        )

    def test_icloud_environment_is_kept_only_with_declared_icloud(self):
        key = "com.apple.developer.icloud-container-environment"
        p = profile()
        p["Entitlements"][key] = ["Development", "Production"]
        p["Entitlements"]["com.apple.developer.icloud-services"] = "*"
        ents, problem = pp.signing_entitlements(p, BUNDLE, {})
        self.assertIsNone(problem)
        self.assertNotIn(key, ents)
        ents, problem = pp.signing_entitlements(p, BUNDLE, {"com.apple.developer.icloud-services": ["CloudKit"]})
        self.assertIsNone(problem)
        self.assertEqual(ents[key], ["Development", "Production"])

    def test_exact_is_kept(self):
        self.assertEqual(pp.signing_entitlements(profile(), BUNDLE, {}), (profile()["Entitlements"], None))

    def test_declared_value_replaces_profile_value(self):
        p = profile()
        p["Entitlements"]["com.apple.developer.associated-domains"] = "*"
        wanted = {"com.apple.developer.associated-domains": ["applinks:example.com"]}
        ents, problem = pp.signing_entitlements(p, BUNDLE, wanted)
        self.assertIsNone(problem)
        self.assertEqual(ents["com.apple.developer.associated-domains"], ["applinks:example.com"])

    def test_declared_key_missing_from_wildcard_profile_stops(self):
        wanted = {"com.apple.developer.homekit": True, "com.apple.developer.healthkit": True}
        self.assertEqual(
            pp.signing_entitlements(profile(app_id=f"{TEAM}.*"), BUNDLE, wanted),
            (None, "missing-entitlements:com.apple.developer.healthkit・com.apple.developer.homekit"),
        )

    def test_declared_values_follow_overridden_bundle_id(self):
        other = "dev.example.fandhe"
        p = profile(app_id=f"{TEAM}.{other}")
        p["Entitlements"]["com.apple.developer.icloud-container-identifiers"] = ["*"]
        p["Entitlements"]["x.nested"] = {}
        wanted = {
            "keychain-access-groups": [f"{TEAM}.{BUNDLE}", f"{TEAM}.*", f"{TEAM}.{BUNDLE}.shared"],
            "com.apple.developer.icloud-container-identifiers": [f"iCloud.{BUNDLE}"],
            "x.nested": {"id": f"{TEAM}.{BUNDLE}"},
        }
        ents, problem = pp.signing_entitlements(p, other, wanted, BUNDLE)
        self.assertIsNone(problem)
        # `<prefix>.<既定 bundle id>` だけを書き換え、ワイルドカードやほかの形は変えない。
        self.assertEqual(
            ents["keychain-access-groups"], [f"{TEAM}.{other}", f"{TEAM}.*", f"{TEAM}.{BUNDLE}.shared"]
        )
        self.assertEqual(ents["com.apple.developer.icloud-container-identifiers"], [f"iCloud.{other}"])
        self.assertEqual(ents["x.nested"], {"id": f"{TEAM}.{BUNDLE}"})

    def test_xcode_vars_are_expanded_with_team_and_effective_bundle_id(self):
        other = "dev.example.fandhe"
        key = "com.apple.developer.ubiquity-kvstore-identifier"
        p = profile(app_id=f"OLDPREFIX.{other}")
        p["Entitlements"][key] = f"{TEAM}.*"
        wanted = {key: "$(TeamIdentifierPrefix)$(CFBundleIdentifier)"}
        ents, problem = pp.signing_entitlements(p, other, wanted, BUNDLE)
        self.assertIsNone(problem)
        # Team は App ID の接頭辞ではなく team-identifier から取る。
        self.assertEqual(ents[key], f"{TEAM}.{other}")

    # 以下 3 つは cargo-fandhe の tests/run.rs の device_entitlements の試験と同じ入力・同じ結果。
    def test_environment_follows_single_profile_value(self):
        for key in (
            "com.apple.developer.devicecheck.appattest-environment",
            "aps-environment",
        ):
            for have, signed in (
                (["development", "production"], "development"),
                ("production", "production"),
                (["production"], "production"),
                ("*", "development"),
            ):
                with self.subTest(key=key, have=have):
                    p = profile(app_id=f"{TEAM}.*")
                    p["Entitlements"][key] = have
                    ents, problem = pp.signing_entitlements(p, BUNDLE, {key: "development"})
                    self.assertIsNone(problem)
                    self.assertEqual(ents[key], signed)
                    # 宣言しなければ署名に入れない。
                    self.assertNotIn(key, pp.signing_entitlements(p, BUNDLE, {})[0])

    def test_app_group_missing_from_profile_stops(self):
        key = "com.apple.security.application-groups"
        p = profile(app_id=f"{TEAM}.*")
        p["Entitlements"][key] = ["group.com.other.widget"]
        wanted = {key: ["group.com.fandhe.widget"]}
        self.assertEqual(
            pp.signing_entitlements(p, BUNDLE, wanted),
            (None, "missing-app-groups:group.com.fandhe.widget"),
        )

    def test_app_group_is_compared_after_expanding_xcode_vars(self):
        key = "com.apple.security.application-groups"
        bundle = "com.example.app"
        p = profile(app_id="T.*")
        p["Entitlements"][key] = ["group.com.example.app"]
        ents, problem = pp.signing_entitlements(p, bundle, {key: ["group.$(CFBundleIdentifier)"]})
        self.assertIsNone(problem)
        self.assertEqual(ents[key], ["group.com.example.app"])

    def test_other_bundle_id_stops(self):
        self.assertEqual(
            pp.signing_entitlements(profile(app_id=f"{TEAM}.com.example.*"), BUNDLE, {}),
            (None, "no-bundle-match"),
        )
        self.assertEqual(pp.signing_entitlements(None, BUNDLE, {}), (None, "no-bundle-match"))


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

    def test_select_prefers_exact_over_wildcard(self):
        exact = self.put("exact", profile(days=10))
        self.put("wildcard", profile(app_id=f"{TEAM}.*", days=300))
        self.assertEqual(self.select(), (0, str(exact)))

    def test_select_falls_back_to_wildcard(self):
        wildcard = self.put("wildcard", profile(app_id=f"{TEAM}.*"))
        self.assertEqual(self.select(), (0, str(wildcard)))

    def test_entitlements_mode(self):
        decoded = Path(self.tmp.name) / "decoded.plist"
        decoded.write_bytes(plistlib.dumps(profile(app_id=f"{TEAM}.*")))
        wanted = Path(self.tmp.name) / "App.entitlements"
        wanted.write_bytes(plistlib.dumps({}))
        code, out = self.run_cli("entitlements", str(decoded), BUNDLE, str(wanted), BUNDLE)
        self.assertEqual(code, 0)
        self.assertEqual(plistlib.loads(out.encode())["application-identifier"], f"{TEAM}.{BUNDLE}")
        wanted.write_bytes(plistlib.dumps({"com.apple.developer.homekit": True}))
        self.assertEqual(
            self.run_cli("entitlements", str(decoded), BUNDLE, str(wanted), BUNDLE),
            (1, "REASON:missing-entitlements:com.apple.developer.homekit"),
        )
        groups = profile(app_id=f"{TEAM}.*")
        groups["Entitlements"]["com.apple.security.application-groups"] = []
        decoded.write_bytes(plistlib.dumps(groups))
        wanted.write_bytes(plistlib.dumps({"com.apple.security.application-groups": ["group.a", "group.b"]}))
        self.assertEqual(
            self.run_cli("entitlements", str(decoded), BUNDLE, str(wanted), BUNDLE),
            (1, "REASON:missing-app-groups:group.a・group.b"),
        )
        decoded.write_bytes(plistlib.dumps(profile(app_id=f"{TEAM}.com.example.*")))
        self.assertEqual(
            self.run_cli("entitlements", str(decoded), BUNDLE, str(wanted), BUNDLE),
            (1, "REASON:no-bundle-match"),
        )

    def test_entitlements_mode_reports_unreadable_input(self):
        good = Path(self.tmp.name) / "good.plist"
        good.write_bytes(plistlib.dumps(profile()))
        broken = Path(self.tmp.name) / "broken.plist"
        broken.write_bytes(b"not a plist")
        missing = Path(self.tmp.name) / "missing.plist"
        cases = [
            (broken, good, "REASON:unreadable-profile"),
            (missing, good, "REASON:unreadable-profile"),
            (good, broken, "REASON:unreadable-entitlements"),
            (good, missing, "REASON:unreadable-entitlements"),
        ]
        for decoded, wanted, reason in cases:
            with self.subTest(decoded=decoded.name, wanted=wanted.name):
                self.assertEqual(
                    self.run_cli("entitlements", str(decoded), BUNDLE, str(wanted), BUNDLE), (1, reason)
                )

    def test_entitlements_mode_reports_wrong_arg_count(self):
        good = Path(self.tmp.name) / "good.plist"
        good.write_bytes(plistlib.dumps(profile()))
        for extra in ((), (BUNDLE, "extra")):
            with self.subTest(extra=extra):
                self.assertEqual(
                    self.run_cli("entitlements", str(good), BUNDLE, str(good), *extra), (1, "REASON:usage")
                )

    def test_check_accepts_wildcard(self):
        wildcard = self.put("wildcard", profile(app_id=f"{TEAM}.*"))
        self.assertEqual(self.run_cli("check", str(wildcard), BUNDLE, TEAM, UDID), (0, str(wildcard)))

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
