"""Compare public native and TypeScript corpus observations, including every finding."""
import argparse
import copy
import json
from pathlib import Path
import corpus

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--native', type=Path, required=True)
parser.add_argument('--typescript', type=Path, required=True)
args = parser.parse_args()

def load(path):
    rows = [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines()]
    assert not corpus.reconcile(corpus.load(), rows)
    return {row['id']: row for row in rows}

def canonical(value):
    if isinstance(value, list):
        return [canonical(item) for item in value]
    if isinstance(value, dict):
        names = {'byteOffset': 'byte_offset', 'byteColumn': 'byte_column',
                 'supportedLine': 'supported_line', 'problemsComplete': 'problems_complete', 'retrievalUri': 'retrieval_uri'}
        # The TS observer also records setup tags. Both observers' outcome/refusal
        # and independent corpus judgments remain required. Finding truncation is
        # independently covered by the shared native/Node/package/browser cases.
        return {names.get(key, key): canonical(item) for key, item in value.items()
                if key not in {'selection', 'preparation', 'findings_truncated'}}
    return value

def agrees(native, typescript):
    return canonical(native) == canonical(typescript)

native, typescript = load(args.native), load(args.typescript)
for case in corpus.load():
    for observed in [native, typescript]:
        assert corpus.judge(case, observed[case['id']]), case['id']
    assert agrees(native[case['id']], typescript[case['id']]), case['id']

case_id = 'document/OBI-01.json#/tests/23'
wrong = copy.deepcopy(native[case_id])
wrong['findings'][0]['location']['pointer'] = '/operations/op/input/properties/\ufffd'
assert not agrees(wrong, typescript[case_id]), 'parity accepted a changed pointer target'
print(json.dumps({'cases': len(native), 'judgments': 'pass', 'findings_and_outcomes_parity': 'pass'}))
