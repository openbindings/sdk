"""Move the applied OpenBindings specification to another commit.

    python3 tools/apply-spec-revision.py FULL_COMMIT SPEC_REPOSITORY

SPEC_REPOSITORY is a local clone with full history, freshly fetched. The commit
must be on its origin/release/0.2 and come after the applied one. Nothing is
fetched, compiled or committed.

Every declaration of the applied commit is rewritten in a temporary copy, and the
checks that need no build run there. This tree changes only after all of them
pass, and then in full or not at all. If the schema or a file of the applied
corpus differs, the move is refused: those need the reviewed update described in
tools/qualification/README.md.
"""
from pathlib import Path
import json
import os
import re
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
REVISION = ROOT / 'tools/qualification/native-revision.txt'
REPLAY = ROOT / 'tools/qualification/replay'
SCHEMA = 'openbindings.schema.json'
MERGED = 'refs/remotes/origin/release/0.2'
STOPS = [getattr(signal, name) for name in ['SIGINT', 'SIGTERM', 'SIGHUP'] if hasattr(signal, name)]
PROSE = ['openbindings.md', 'http-discovery.md']
CHECKS = [['node', 'tools/verify-spec.mjs', '.', '{spec}', '{new}', '--self-test'],
          [sys.executable, 'tools/verify-authority-pins.py', '--self-test'],
          [sys.executable, 'tools/verify-evaluator-inputs.py', '--self-test'],
          [sys.executable, 'tools/verify-fixture-digests.py', '--self-test'],
          [sys.executable, 'tools/verify-doc-links.py'],
          [sys.executable, 'tools/package-candidate.py', '--self-test']]


def git(directory, *arguments, accept=(0,)):
    result = subprocess.run(['git', '-C', str(directory), *map(str, arguments)], stdout=subprocess.PIPE)
    if result.returncode not in accept:
        raise SystemExit(f'git {" ".join(map(str, arguments))} failed in {directory}')
    return result.stdout.decode()


def clone(source, target, commit):
    git(source, '-c', 'init.defaultBranch=main', 'clone', '--quiet', '--shared', '--no-checkout', source, target)
    git(target, 'checkout', '--quiet', '--detach', commit)
    return target


def rewrite(text, old, new):
    """Replace the full commit and each abbreviation of at least seven digits."""
    return re.sub(rf'(?<![0-9a-f]){old[:7]}[0-9a-f]*',
                  lambda found: new[:len(found[0])] if old.startswith(found[0]) else found[0], text)


def declarations(tree, commit):
    """Tracked files naming a commit. Released changelog entries keep theirs."""
    for name in git(tree, 'grep', '-l', commit[:7], accept=(0, 1)).splitlines():
        text = (tree / name).read_bytes().decode()
        end = len(text)
        if name == 'CHANGELOG.md':
            headings = [match.start() for match in re.finditer(r'^## ', text, re.M)]
            end = headings[1] if len(headings) > 1 else end
        if commit[:7] in text[:end]:
            yield name, text[:end], text[end:]


def check_order(repository, old, new):
    """The new commit must be merged and must come after the applied one."""
    for earlier, later, problem in [(new, MERGED, f'is not on {MERGED}'), (old, new, f'does not come after {old}')]:
        command = ['git', '-C', str(repository), 'merge-base', '--is-ancestor', earlier, later]
        if subprocess.run(command).returncode:
            raise SystemExit(f'{new} {problem}. Nothing was changed.')


def check_links(tree, spec, new):
    """Each link into the specification must name a file and heading that exist there."""
    anchors = runpy.run_path(str(ROOT / 'tools/verify-doc-links.py'))['anchors']
    links = git(tree, 'grep', '-h', '-o', '-I', '-E', f'openbindings/spec/blob/{new}/[^) >"]+', accept=(0, 1))
    for link in sorted(set(links.split())):
        name, _, fragment = link.partition(new + '/')[2].partition('#')
        if not (spec / name).is_file() or fragment and fragment not in anchors(spec / name):
            raise SystemExit(f'The specification has no {name}#{fragment} at {new}. Nothing was changed.')


def check_inputs(spec):
    """The schema the SDK embeds and the corpus it replays must be the ones already reviewed."""
    sys.path.insert(0, str(REPLAY))
    cases, digest = runpy.run_path(str(REPLAY / 'native-corpus.py'))['load'](spec)
    applied = json.loads((ROOT / 'tools/qualification/applied-corpus.json').read_text())
    embedded = ROOT / 'crates/openbindings-internal-schema/schemas' / SCHEMA
    differs = [name for name, same in [(SCHEMA, (spec / SCHEMA).read_bytes() == embedded.read_bytes()),
                                       ('the conformance corpus', applied == dict(cases=len(cases), corpusSha256=digest))] if not same]
    if differs:
        raise SystemExit(f'The move needs review, because this differs: {", ".join(differs)}. Nothing was changed.')


def prepare(copy, spec, old, new):
    """Move the copy and check it. Returns each changed file's bytes before and after."""
    changes = {}
    for name, current, released in list(declarations(copy, old)):
        before = (copy / name).read_bytes()
        changes[name] = before, (rewrite(current, old, new) + released).encode()
        (copy / name).write_bytes(changes[name][1])
    if left := [name for name, *_ in declarations(copy, old)]:
        raise SystemExit(f'These would still name {old}: {", ".join(left)}. Nothing was changed.')
    check_links(copy, spec, new)
    for command in CHECKS:
        command = [word.format(spec=spec, new=new) for word in command]
        if subprocess.run(command, cwd=copy).returncode:
            raise SystemExit(f'{command[1]} failed. Nothing was changed.')
    return changes


def replace(changes):
    """Put every new file in place, or none of them."""
    staged, moved = {}, []
    try:
        for name, versions in changes.items():
            # Both versions are written first, so undoing only renames: no space, write permission or Git index needed.
            for version, content in zip(['before', 'after'], versions):
                handle, staged[name, version] = tempfile.mkstemp(dir=(ROOT / name).parent)
                with open(handle, 'wb') as output:
                    output.write(content)
                shutil.copymode(ROOT / name, staged[name, version])
        if edited := [name for name, (before, _) in changes.items() if (ROOT / name).read_bytes() != before]:
            raise SystemExit(f'Edited while the checks ran: {", ".join(edited)}. Nothing was changed.')
        for name in changes:
            moved.append(name)
            os.replace(staged[name, 'after'], ROOT / name)
    except BaseException:
        for stop in STOPS:
            signal.signal(stop, signal.SIG_IGN)  # a second stop must not cut the undo short
        for name in moved:
            os.replace(staged[name, 'before'], ROOT / name)
        raise
    finally:
        for path in staged.values():
            Path(path).unlink(missing_ok=True)


def main():
    if len(sys.argv) != 3 or not re.fullmatch('[0-9a-f]{40}', sys.argv[1]):
        raise SystemExit(__doc__)
    for stop in STOPS:
        signal.signal(stop, signal.default_int_handler)  # being stopped also undoes
    new, repository, old = sys.argv[1], Path(sys.argv[2]).resolve(), REVISION.read_text().strip()
    if git(ROOT, 'status', '--porcelain', '--untracked-files=no'):
        raise SystemExit('Commit or set aside the changes to tracked files first')
    if new == old:
        raise SystemExit(f'{new} is already the applied commit')
    check_order(repository, old, new)
    with tempfile.TemporaryDirectory() as temporary:
        spec = clone(repository, Path(temporary) / 'spec', new)
        check_inputs(spec)
        copy = clone(ROOT, Path(temporary) / 'sdk', git(ROOT, 'rev-parse', 'HEAD').strip())
        changes = prepare(copy, spec, old, new)
    replace(changes)
    print(git(ROOT, 'diff', '--stat'))
    print(f'Applied {new}. Read what changed before committing:\n'
          f'git -C {repository} diff {old[:8]} {new[:8]} -- {" ".join(PROSE)}')


if __name__ == '__main__':
    main()
