"""Bind applied-revision declarations to the SDK's pinned qualification inputs."""
import argparse
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / 'crates/openbindings-schema-evaluator-test-support/fixtures/alignment.json'
DECLARATIONS = [
    ('crates/openbindings/src/conformance/effective/api.rs', 'SPEC_REVISION', 'native_revision'),
    ('packages/typescript/src/native-draft.ts', 'NATIVE_DRAFT_REVISION', 'native_revision'),
    ('crates/openbindings/src/version.rs', 'APPLIED_SPEC_REVISION', 'spec_revision'),
    ('crates/openbindings-http-discovery/src/lib.rs', 'APPLIED_COMPANION_REVISION', 'spec_revision'),
    ('packages/typescript/src/http-discovery.ts', 'APPLIED_COMPANION_REVISION', 'spec_revision'),
    *[(f'crates/openbindings-{role}/src/lib.rs', 'APPLIED_INTERFACE_REVISION', 'interfaces_revision')
      for role in ['context', 'invocation', 'kind-description', 'source-pull', 'schema-comparison']],
]


def declaration_pattern(path, name):
    if path.endswith('.ts'):
        return rf'^export const {name} =\s*"([^"]*)";$'
    return rf'^(?:pub(?:\(crate\))? )?const {name}: &str = "([^"]*)";$'


def check(sources, pins):
    assert pins['native_revision'] == pins['spec_revision'], 'Both readers must qualify the applied revision'
    for path, name, authority in DECLARATIONS:
        expected = pins[authority]
        assert re.fullmatch('[0-9a-f]{40}', expected), f'invalid pinned revision: {authority}'
        declarations = re.findall(
            declaration_pattern(path, name), sources[path], re.MULTILINE)
        assert declarations == [expected], f'{path}: {name} does not identify the pinned {authority}'


def controls(sources, pins):
    rejected = 0
    for path, name, authority in DECLARATIONS:
        for mutation in ['stale', 'missing', 'duplicate']:
            changed = dict(sources)
            declaration = re.search(declaration_pattern(path, name), sources[path], re.MULTILINE)[0]
            replacement = {
                'stale': declaration.replace(pins[authority], '0' * 40),
                'missing': '',
                'duplicate': declaration + '\n' + declaration,
            }[mutation]
            changed[path] = changed[path].replace(declaration, replacement)
            try:
                check(changed, pins)
            except AssertionError:
                rejected += 1
            else:
                raise AssertionError(f'accepted {mutation} authority declaration: {path}')
    return rejected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    pins = json.loads(MANIFEST.read_text(encoding='utf-8'))
    pins['native_revision'] = (ROOT / 'tools/qualification/native-revision.txt').read_text().strip()
    sources = {path: (ROOT / path).read_text(encoding='utf-8') for path, _, _ in DECLARATIONS}
    check(sources, pins)
    print(json.dumps({'status': 'pass', 'declarations': len(DECLARATIONS),
                      'rejected_mutations': controls(sources, pins) if args.self_test else 0}))


if __name__ == '__main__':
    main()
