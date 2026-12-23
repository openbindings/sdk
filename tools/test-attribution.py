#!/usr/bin/env python3
"""Test which files attribution.py collects and which gaps it reports, on synthetic packages."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import attribution

TEXT = b"Permission is hereby granted, free of charge\n"


class Attribution(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name).resolve()

    def paths(self, name, files, stored=False):
        root = self.dir / name
        for file in files:
            (root / file).parent.mkdir(parents=True, exist_ok=True)
            (root / file).write_bytes(files[file] if isinstance(files, dict) else TEXT)
        package = {
            "id": name, "name": name, "version": "1.0.0", "license": "MIT", "repository": None,
            "source": "registry+https://example.test/index", "manifest_path": str(root / "Cargo.toml"),
        }
        notice = {"path": "upstream/LICENSE", "sha256": attribution.digest(TEXT), "retrieved_from": "url"}
        retrieved = {(name, "1.0.0"): [notice]} if stored else {}
        record, bodies = attribution.package_record(package, retrieved, {notice["sha256"]: TEXT})
        self.assertEqual([n["path"] for n in record["notices"]], list(bodies))
        return list(bodies)

    def test_license_directories_and_other_notice_names_are_found(self):
        files = [".licenses/Someone-MIT", "AUTHORS", "GZIP-NOTICES.md", "LICENSE", "LICENSES/MIT.txt", "THIRD_PARTY",
                 "UNLICENSE", "src/authors.rs"]
        self.assertEqual(self.paths("full", files), files[:-1])

    def test_only_the_packages_own_terms_close_a_gap(self):
        for number, files in enumerate([
            [], ["AUTHORS"], ["NOTICE"], ["THIRD-PARTY-NOTICES.txt"], ["LICENSE-THIRD-PARTY"], ["vendor/LICENSE"],
            ["vendor/LICENSES/MIT.txt"], ["LICENSE-vendored"], ["LICENSES/MIT.txt"], [".licenses/Someone-MIT"],
            ["license.rs"], ["LICENSE-Apache-2.0"], {"LICENSE": b"Licensed under MIT. See the repository.\n"},
        ]):
            with self.subTest(files=files):
                with self.assertRaisesRegex(ValueError, f"for gap{number} 1.0.0"):
                    self.paths(f"gap{number}", files)
                self.assertEqual(self.paths(f"gap{number}", files, stored=True), [*files, "upstream/LICENSE"])
        for number, file in enumerate(["LICENSE-other-bits", ".licenses/Someone-MIT"]):
            with self.subTest(pointed=file):
                files = {"LICENSE": f"See {file}.\n".encode(), file: TEXT}
                self.assertEqual(self.paths(f"pointed{number}", files), sorted(files))
        for number, file in enumerate(["LICENSE", "UNLICENSE", "COPYING.md", "license-mit", "LICENSE.MIT.txt"]):
            with self.subTest(file=file):
                self.assertEqual(self.paths(f"own{number}", [file]), [file])


if __name__ == "__main__":
    unittest.main()
