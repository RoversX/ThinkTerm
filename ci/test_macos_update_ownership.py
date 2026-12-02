"""Check the macOS installer replacement boundary using disposable app bundles."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile


INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"


class BundleUpdate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.apps = self.root / "Applications"
        self.app = self.apps / "ThinkTerm.app"
        self.prefix = self.root / "prefix"
        self.tools = self.root / "tools"
        self.tools.mkdir()
        self.env = dict(HOME=str(self.root), PATH=f"{self.tools}:/usr/bin:/bin",
                        HOMEBREW_CASKROOM=str(self.root / "brew/Caskroom"))
        if sys.platform != "darwin":
            self.tool("xattr", '''
case "$1" in
    -w) printf '%s' "$3" > "$4/fixture-xattr-$2";;
    -p) cat "$3/fixture-xattr-$2";;
esac''')
            self.tool("uname", 'case "$1" in -s) echo Darwin;; -m) echo x86_64;; *) exec /usr/bin/uname "$@";; esac')
            self.tool("stat", 'exec /usr/bin/stat -c "%d:%i" "$3"')
            self.tool("ditto", 'exec /usr/bin/unzip -qq "$3" -d "$4"')
        self.archive = self.root / "package.zip"
        self.package("old")
        self.run_install()
        self.receipt = self.prefix / "share/thinkterm/install-manifest"
        receipt = dict(line.split("=", 1) for line in self.receipt.read_text().splitlines())
        self.identity = receipt["app_file_id"] + "/" + receipt["app_install_id"]
        self.package("new")

    def tool(self, name, body):
        path = self.tools / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    def package(self, content):
        binary = self.root / "fixture"
        binary.write_text(content)
        binary.chmod(0o755)
        with zipfile.ZipFile(self.archive, "w") as archive:
            archive.write(binary, "ThinkTerm.app/Contents/MacOS/thinkterm")

    def run_install(self, guarded=False, app_dir=None, success=True):
        env = self.env.copy()
        if guarded:
            env["THINKTERM_UPDATE_APP_ID"] = self.identity
        proc = subprocess.run(["sh", str(INSTALLER), "--desktop", "--version", "1.0.0",
                               "--from", str(self.archive), "--prefix", str(self.prefix),
                               "--app-dir", str(app_dir or self.apps)], env=env,
                              capture_output=True, text=True, timeout=30)
        self.assertEqual(proc.returncode == 0, success, proc.stdout + proc.stderr)

    def test_owned_bundle_updates_in_place(self):
        self.run_install(guarded=True)
        self.assertEqual((self.app / "Contents/MacOS/thinkterm").read_text(), "new")
        self.assertFalse(list(self.apps.glob(".thinkterm-install.*")))

    def test_an_old_bundle_that_will_not_delete_still_records_the_new_one(self):
        self.tool("rm", '''
for arg; do
    case "$arg" in */previous/ThinkTerm.app) echo "rm: locked file" >&2; exit 1;; esac
done
exec /bin/rm "$@"''')
        self.run_install(guarded=True)
        self.assertEqual((self.app / "Contents/MacOS/thinkterm").read_text(), "new")
        receipt = dict(line.split("=", 1) for line in self.receipt.read_text().splitlines())
        self.assertNotEqual(receipt["app_file_id"] + "/" + receipt["app_install_id"], self.identity)
        self.assertEqual(len(list(self.apps.glob(".thinkterm-install.*/previous/ThinkTerm.app"))), 1)

    def test_staging_left_by_a_killed_run_goes_once_a_day_old(self):
        stale, kept, fresh = (self.apps / f".thinkterm-install.{name}" for name in ("stale", "kept", "fresh"))
        for staging in (stale, kept, fresh):
            (staging / "new/ThinkTerm.app").mkdir(parents=True)
            (staging / "previous").mkdir()
        (kept / "previous/ThinkTerm.app").mkdir()
        for staging in (stale, kept):
            os.utime(staging, (0, 0))
        self.run_install(guarded=True)
        self.assertFalse(stale.exists())
        self.assertTrue((kept / "previous/ThinkTerm.app").is_dir())
        self.assertTrue(fresh.exists())

    def test_adoption_preserves_app_and_receipt(self):
        version = Path(self.env["HOMEBREW_CASKROOM"]) / "thinkterm/1.0"
        version.mkdir(parents=True)
        (version / "ThinkTerm.app").symlink_to(self.app)
        before = self.receipt.read_bytes()
        self.run_install(guarded=True, success=False)
        self.assertEqual((self.app / "Contents/MacOS/thinkterm").read_text(), "old")
        self.assertEqual(before, self.receipt.read_bytes())

    def test_staging_without_a_new_ownership_token_preserves_the_old_install(self):
        self.tool("uuidgen", "exit 1")
        before = self.receipt.read_bytes()
        self.run_install(guarded=True, success=False)
        self.assertEqual((self.app / "Contents/MacOS/thinkterm").read_text(), "old")
        self.assertEqual(before, self.receipt.read_bytes())

    def test_different_destination_cannot_remove_existing_install(self):
        other = self.root / "second"
        shutil.copytree(self.apps, other)
        self.run_install(guarded=True, app_dir=other, success=False)
        for base in (self.apps, other):
            self.assertEqual((base / "ThinkTerm.app/Contents/MacOS/thinkterm").read_text(), "old")

    def test_changed_directory_is_restored_when_captured(self):
        self.env["FIXTURE_APP"] = str(self.app)
        self.tool("mv", '''
if [ "$1" = "$FIXTURE_APP" ]; then
    /bin/mv "$1" "$FIXTURE_APP.original"
    mkdir "$1"
    echo replacement > "$1/marker"
fi
exec /bin/mv "$@"''')
        self.run_install(guarded=True, success=False)
        self.assertEqual((self.app / "marker").read_text().strip(), "replacement")
        self.assertEqual((self.apps / "ThinkTerm.app.original/Contents/MacOS/thinkterm").read_text(), "old")


if __name__ == "__main__":
    unittest.main()
