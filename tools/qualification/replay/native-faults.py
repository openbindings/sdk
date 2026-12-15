"""Check native resolution and schema precedence errors against the pinned native corpus, using a disposable build."""
import argparse
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
GATE = runpy.run_path(str(HERE / 'native-corpus.py'))
SWITCH = 'OB_TEST_NATIVE_FAULT'
# Rule, zero-based case within its fixture file, exact number of missed cases.
WITNESSES = {
    'unavailable-as-absent': (15, 17, 20),
    'absent-as-unavailable': (16, 22, 1),
    'missing-as-unavailable': (16, 7, 4),
    'cycle-as-unavailable': (16, 15, 5),
    'accept-siblings': (15, 18, 4),
    'reject-extensions': (15, 0, 1),
}


def build(root):
    for directory in ('crates', 'tools/conformance-observer'):
        shutil.copytree(ROOT / directory, root / directory,
                        ignore=shutil.ignore_patterns('target', '.git', 'node_modules'))
    for path in ('Cargo.toml', 'rust-toolchain.toml'):
        shutil.copy2(ROOT / path, root)
    path = root / 'crates/openbindings/src/native.rs'
    source = path.read_text()

    def active(name):
        return f'std::env::var("{SWITCH}").as_deref() == Ok("{name}")'

    gap = 'Stop::Incomplete(Gap::Unavailable)'
    absent = 'Stop::Invalid(Violation::AbsentResource)'
    siblings = 's == "$ref" || s.starts_with("x-")'
    edits = {
        gap: ('unavailable-as-absent', absent),
        absent: ('absent-as-unavailable', gap),
        'Stop::Invalid(Violation::Missing)': ('missing-as-unavailable', gap),
        'Stop::Invalid(Violation::Cycle)': ('cycle-as-unavailable', gap),
        siblings: ('accept-siblings', 'true'),
    }
    # Mark all sites before inserting any replacement containing another site.
    for site, (name, _) in edits.items():
        if source.count(site) != 1:
            raise ValueError(f'Native mutation site changed: {site}')
        source = source.replace(site, f'@{name}@')
    for site, (name, faulty) in edits.items():
        normal = site
        if site == siblings:
            normal = f's == "$ref" || (!({active("reject-extensions")}) && s.starts_with("x-"))'
        source = source.replace(f'@{name}@', f'if {active(name)} {{ {faulty} }} else {{ {normal} }}')
    path.write_text(source)
    schema = root / 'crates/openbindings-internal-schema/src'
    for file, marker, fault, change in [
        ('space/catalog.rs', 'assert_eq!(core.sources.len(), CORE);', 'missing-defaults',
         'core.names.clear();'),
        ('space.rs', 'match (local.get(name), packaged.name(name)) {', 'ignore-contained',
         'if let Some(found) = packaged.name(name) { return Some(found); }'),
    ]:
        path = schema / file
        source = path.read_text()
        if source.count(marker) != 1:
            raise ValueError(f'Schema mutation site changed: {file}')
        injected = f'if {active(fault)} {{ {change} }}'
        replacement = marker + injected if fault == 'missing-defaults' else injected + marker
        path.write_text(source.replace(marker, replacement))
    env = dict(os.environ, CARGO_TARGET_DIR=str(root / 'target'),
               CARGO_PROFILE_DEV_DEBUG='0', CARGO_INCREMENTAL='0')
    subprocess.run(['cargo', 'build', '--offline', '--locked', '--manifest-path',
                    'tools/conformance-observer/Cargo.toml', '--features', 'native-qualification',
                    '--bin', 'sdk-production-observer'], cwd=root, env=env, check=True, timeout=420)
    return root / 'target/debug/sdk-production-observer'


def check(spec, binary, receipt):
    cases, digest = GATE['load'](spec)
    docs = [case for case in cases if case['action'] == 'validate-document']
    if digest != 'f8bdc9322f1abc17be77522dfc4cfdc11ecc1f7b34a33c13464ba8fbdd55e047' or len(docs) != 500:
        raise ValueError('Unexpected native corpus')
    results = {}
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        path = root / 'observations.jsonl'
        os.environ.pop(SWITCH, None)
        clean = GATE['run'](cases, binary, path)
        if not all(GATE['passes'](c, clean[c['id']]) for c in cases):
            raise ValueError('Production observer failed')
        test_binary = build(root)
        if GATE['run'](cases, test_binary, path) != clean:
            raise ValueError('Inactive mutations changed an observation')
        for name, (rule, index, count) in WITNESSES.items():
            os.environ[SWITCH] = name
            observed = GATE['run'](docs, test_binary, path)
            missed = [c['id'] for c in docs if not GATE['passes'](c, observed[c['id']])]
            witness = f'document/OBI-{rule}.json#/tests/{index}'
            if witness not in missed or len(missed) != count:
                raise ValueError((name, witness, count, missed))
            print(name, len(missed), witness, flush=True)
            results[name] = dict(missed=missed, witness=witness, production=clean[witness],
                                 faulty=observed[witness])
        # Pin the complete set of affected scenarios. An unrelated failure must
        # never substitute for losing a default or bypassing the local owner.
        value_errors = {
            'missing-defaults': ('VALUES-81', {'VALUES-81', 'VALUES-82', 'VALUES-84',
                                                *(f'VALUES-{i}' for i in range(85, 92))}),
            'ignore-contained': ('VALUES-84', {'VALUES-56', 'VALUES-83', 'VALUES-84', 'NATIVE-12'}),
        }
        for name, (witness, expected) in value_errors.items():
            os.environ[SWITCH] = name
            observed = GATE['run'](cases, test_binary, path)
            missed = [c['id'] for c in cases if not GATE['passes'](c, observed[c['id']])]
            print(name, missed, flush=True)
            if set(missed) != expected:
                raise ValueError((name, expected, missed))
            results[name] = dict(missed=missed, witness=witness, production=clean[witness],
                                 faulty=observed[witness])
    receipt.write_text(json.dumps(dict(corpus=digest, cases=len(cases), documents=len(docs), results=results), indent=2)+'\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('spec', type=Path)
    parser.add_argument('binary', type=Path)
    parser.add_argument('receipt', type=Path)
    args = parser.parse_args()
    check(args.spec, args.binary, args.receipt)
