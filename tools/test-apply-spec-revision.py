#!/usr/bin/env python3
"""Test that apply-spec-revision.py moves every declaration or none, on small stand-in repositories."""
from pathlib import Path
from unittest import mock
import importlib.util
import itertools
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parent
REAL = ["apply-spec-revision.py", "verify-doc-links.py", "qualification/replay/native-corpus.py", "qualification/replay/corpus.py"]
# For every Git command here, the tool's included.
for number, (key, value) in enumerate({"user.name": "test", "user.email": "test@example.test", "core.autocrlf": "false"}.items()):
    os.environ |= {"GIT_CONFIG_COUNT": str(number + 1), f"GIT_CONFIG_KEY_{number}": key, f"GIT_CONFIG_VALUE_{number}": value}


def git(directory, *arguments):
    return subprocess.run(["git", "-C", str(directory), *map(str, arguments)], check=True,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode().strip()


def write(directory, files):
    for name, text in files.items():
        (directory / name).parent.mkdir(parents=True, exist_ok=True)
        (directory / name).write_bytes(text.encode())


def commit(directory, files):
    write(directory, files)
    git(directory, "add", "-A")
    git(directory, "commit", "-q", "-m", "change")
    return git(directory, "rev-parse", "HEAD")


class ApplySpecRevision(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = Path(temporary.name).resolve()

        # A specification with an older commit, the applied one, and two merged later. One is only local.
        origin, self.spec, self.sdk = directory / "origin", directory / "spec", directory / "sdk"
        origin.mkdir()
        git(origin, "init", "-q")
        git(origin, "checkout", "-q", "-b", "release/0.2")
        corpus = {f"conformance/{name}.json": "{}" for name in ["fixture.schema", "scenario.schema"]}
        corpus["conformance/manifest.json"] = '{"files": [], "scenarioFiles": []}'
        self.older = commit(origin, {**corpus, "openbindings.schema.json": "{}", "openbindings.md": "# Names\n\nFirst.\n"})
        self.applied = commit(origin, {"openbindings.md": "# Names\n\nSecond.\n"})
        self.merged = commit(origin, {"openbindings.md": "# Names\n\nThird.\n"})
        self.renamed = commit(origin, {"openbindings.md": "# Other names\n\nThird.\n"})
        self.recased = commit(origin, {"openbindings.md": "# Names\n", "conformance/fixture.schema.json": "[]"})
        git(directory, "clone", "-q", origin, self.spec)
        git(self.spec, "checkout", "-q", "--detach", self.merged)
        self.unmerged = commit(self.spec, {"openbindings.md": "# Names\n\nNot merged.\n"})

        # An SDK that names the applied commit in full, shortened, linked and in a released changelog entry.
        self.sdk.mkdir()
        git(self.sdk, "init", "-q")
        for name in REAL:
            (self.sdk / "tools" / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(TOOLS / name, self.sdk / "tools" / name)
        write(self.sdk, {
            "tools/qualification/native-revision.txt": self.applied + "\n",
            "crates/openbindings-internal-schema/schemas/openbindings.schema.json": "{}",
            "README.md": f"Applies {self.applied}, or {self.applied[:7]}.\n",
            "docs/names.md": f"See https://github.com/openbindings/spec/blob/{self.applied}/openbindings.md#names\n",
            "CHANGELOG.md": f"# Changes\n\n## Next\n\n{self.applied[:8]}\n\n## Released\n\n{self.applied[:8]}\n",
        })
        self.tool = self.load()
        sys.path.insert(0, str(self.sdk / "tools/qualification/replay"))
        self.addCleanup(sys.path.remove, sys.path[0])
        native = importlib.util.spec_from_file_location("native_corpus", self.sdk / "tools/qualification/replay/native-corpus.py")
        module = importlib.util.module_from_spec(native)
        native.loader.exec_module(module)
        digest = module.load(self.spec)[1]
        commit(self.sdk, {"tools/qualification/applied-corpus.json": f'{{"cases": 0, "corpusSha256": "{digest}"}}'})
        self.before = self.files()

    def load(self):
        found = importlib.util.spec_from_file_location("apply_spec_revision", self.sdk / "tools/apply-spec-revision.py")
        tool = importlib.util.module_from_spec(found)
        found.loader.exec_module(tool)
        tool.CHECKS = []
        return tool

    def files(self):
        """Every file of the SDK, tracked or not."""
        return {str(path.relative_to(self.sdk)): path.read_bytes() for path in sorted(self.sdk.rglob("*"))
                if path.is_file() and not {".git", "__pycache__"} & set(path.relative_to(self.sdk).parts)}

    def move(self, new):
        with mock.patch.object(sys, "argv", ["apply-spec-revision.py", new, str(self.spec)]), mock.patch("builtins.print"):
            self.tool.main()

    def assert_refused(self, new, reason, error=SystemExit):
        with self.assertRaisesRegex(error, reason):
            self.move(new)
        self.assertEqual(self.files(), self.before)
        self.assertEqual(git(self.sdk, "status", "--porcelain", "--untracked-files=no"), "")

    def test_a_merged_later_commit_moves_every_declaration(self):
        self.move(self.merged)
        old, new = self.applied.encode(), self.merged.encode()
        expected = {name: text.replace(old, new).replace(old[:8], new[:8]).replace(old[:7], new[:7]) for name, text in self.before.items()}
        released = self.before["CHANGELOG.md"].partition(b"## Released")[1:]
        expected["CHANGELOG.md"] = expected["CHANGELOG.md"].partition(b"## Released")[0] + b"".join(released)
        self.assertEqual(self.files(), expected)
        self.assertNotEqual(expected, self.before)

    def test_unmerged_and_older_commits_are_refused(self):
        self.assert_refused(self.unmerged, "is not on refs/remotes/origin/release/0.2")
        self.assert_refused(self.older, "does not come after")

    def test_a_failed_write_changes_nothing(self):
        changed = 4  # README.md, docs/names.md, CHANGELOG.md and native-revision.txt
        for function, count in [("tempfile.mkstemp", 2 * changed), ("shutil.copymode", 2 * changed), ("os.replace", changed)]:
            owner, name = function.split(".")
            original = getattr(getattr(self.tool, owner), name)
            for failing in range(count):
                calls = itertools.count()

                def fail(*arguments, **options):
                    if next(calls) == failing:
                        raise OSError("no space")
                    return original(*arguments, **options)

                with self.subTest(function=function, failing=failing), mock.patch.object(getattr(self.tool, owner), name, fail):
                    self.assert_refused(self.merged, "no space", OSError)

    def test_undoing_needs_neither_write_permission_nor_the_git_index(self):
        # Windows refuses to rename over a read-only file, so there nothing would move at all.
        for name in ["README.md", "CHANGELOG.md"] if os.name != "nt" else []:
            (self.sdk / name).chmod(0o444)
            self.addCleanup((self.sdk / name).chmod, 0o644)
        lock, original, calls = self.sdk / ".git/index.lock", os.replace, itertools.count()

        def fail(*arguments):
            if next(calls) == 3:
                lock.touch()
                raise OSError("no space")
            return original(*arguments)

        self.addCleanup(lock.unlink, missing_ok=True)
        with mock.patch.object(self.tool.os, "replace", fail), self.assertRaisesRegex(OSError, "no space"):
            self.move(self.merged)
        self.assertEqual(self.files(), self.before)

    def test_stopping_twice_changes_nothing(self):
        for stop in self.tool.STOPS:
            self.addCleanup(signal.signal, stop, signal.getsignal(stop))
        for stop in self.tool.STOPS:
            original, calls = os.replace, itertools.count()

            def interrupted(*arguments):
                original(*arguments)
                if next(calls) in (1, 2):  # during the move, then during the undo
                    signal.raise_signal(stop)

            with self.subTest(stop=stop.name), mock.patch.object(self.tool.os, "replace", interrupted), self.assertRaises(KeyboardInterrupt):
                self.move(self.merged)
            self.assertEqual(self.files(), self.before)

    def test_a_late_refusal_changes_nothing(self):
        self.assert_refused(self.renamed, "has no openbindings.md#names")
        self.assert_refused(self.recased, "the conformance corpus")
        self.tool.CHECKS = [[sys.executable, "-c", "pass"], [sys.executable, "-c", "raise SystemExit(1)"]]
        self.assert_refused(self.merged, "failed. Nothing was changed")
        with mock.patch.object(self.tool, "rewrite", lambda text, old, new: text):
            self.assert_refused(self.merged, "would still name")

    def test_the_checks_see_the_moved_copy_and_not_this_tree(self):
        seen = ("import pathlib, sys; assert sys.argv[1] in pathlib.Path('README.md').read_text();"
                "assert sys.argv[1] not in pathlib.Path(sys.argv[2], 'README.md').read_text()")
        self.tool.CHECKS = [[sys.executable, "-c", seen, "{new}", str(self.sdk)]]
        self.move(self.merged)

    def test_an_edit_made_during_the_checks_is_kept(self):
        self.tool.CHECKS = [[sys.executable, "-c", "import sys; open(sys.argv[1], 'a').write('mine')", str(self.sdk / "README.md")]]
        with self.assertRaisesRegex(SystemExit, "Edited while the checks ran: README.md"):
            self.move(self.merged)
        self.assertEqual(self.files(), {**self.before, "README.md": self.before["README.md"] + b"mine"})


if __name__ == "__main__":
    unittest.main()
