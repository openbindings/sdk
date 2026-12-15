"""Local resource-aware draft replay. Feed identical requests to native Rust and Node."""
import argparse
import collections
import json
from pathlib import Path
import runpy
import subprocess

import corpus

HERE = Path(__file__).resolve().parent
DRAFT = runpy.run_path(str(HERE / 'native-corpus.py'))


def canonical(row):
    # Only Node reports preparation separately for validate-operation-values.
    # Compare every individual evaluation, including any preparation failure.
    names = {'byteOffset': 'byte_offset', 'byteColumn': 'byte_column',
             'supportedLine': 'supported_line', 'findingsTruncated': 'findings_truncated',
             'usesNativeReferences': 'uses_native_references',
             'retrievalUri': 'retrieval_uri', 'problemsComplete': 'problems_complete'}

    def translate(value):
        if isinstance(value, dict):
            return {names.get(k, k): translate(v) for k, v in value.items()}
        if isinstance(value, list):
            return [translate(v) for v in value]
        return value

    return translate({k: v for k, v in row.items() if k != 'preparation'})


def observations(cases, stream, command, output):
    result = subprocess.run(command, input=stream, stdout=subprocess.PIPE, timeout=180, check=True)
    output.write_bytes(result.stdout)
    rows = [json.loads(line) for line in result.stdout.splitlines()]
    errors = corpus.reconcile(cases, rows)
    if errors:
        raise ValueError(errors)
    return {row['id']: row for row in rows}


def replay(cases, stream, command, output):
    observed = observations(cases, stream, command, output)
    controls = 0
    for case in cases:
        row = observed[case['id']]
        if not DRAFT['passes'](case, row):
            raise ValueError((case['id'], case['expected'], row))
        if case['action'] == 'validate-document':
            for wrong in DRAFT['negative_controls'](case, row):
                if DRAFT['passes'](case, wrong):
                    raise ValueError(('accepted wrong answer', wrong))
                controls += 1
    print(output, 'passed', len(observed), 'rejected wrong answers', controls)
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('spec', type=Path)
    parser.add_argument('binary', type=Path)
    parser.add_argument('reports', type=Path, help='native-report example binary')
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    schema = HERE.parents[2] / 'crates/openbindings-internal-schema/schemas/openbindings.schema.json'
    if schema.read_bytes() != (args.spec / 'openbindings.schema.json').read_bytes():
        raise ValueError('Unexpected draft schema')
    cases, digest = DRAFT['load'](args.spec)
    pin = json.loads((HERE.parent / 'applied-corpus.json').read_text(encoding='utf-8'))
    if pin != dict(cases=len(cases), corpusSha256=digest):
        raise ValueError(('Unexpected applied corpus', len(cases), digest))
    by_id = {c['id']: c for c in cases}
    if len(cases) != len(by_id):
        raise ValueError('Duplicate manifest case')
    request = DRAFT['request']
    baseline = corpus.historical_cases()
    revisions = DRAFT["check_baseline"](baseline, by_id)
    print('corpusDigest', digest, 'unchanged inputs', len(baseline), 'revisions', revisions)
    args.output.mkdir(parents=True, exist_ok=True)
    stream = b''.join((json.dumps(request(c)) + '\n').encode() for c in cases)
    (args.output / 'requests.jsonl').write_bytes(stream)
    rust = replay(cases, stream, [args.binary], args.output / 'rust.jsonl')
    node = replay(cases, stream, ['node', HERE / 'native-node.mjs'], args.output / 'node.jsonl')
    reports = observations(cases, stream, [args.reports], args.output / 'reports.jsonl')
    findings = proofs = chains = sites = schemas = 0
    for key, row in rust.items():
        row['draft'] = reports[key]['draft']
        proof = row['draft'].get('proof')
        if proof:
            proofs += 1
            chains += len(proof['chains'])
            sites += sum(map(len, proof['chains']))
            schemas += len(proof['schemas'])
        for finding in row['draft'].get('report', {}).get('findings', []):
            findings += 1
            location = finding['location']
            if location and location['pointer'] is not None:
                location['pointer'] = json.loads(location['pointer'])
        if canonical(row) != canonical(node[key]):
            raise ValueError(('Rust/Node mismatch', key, row, node[key]))
    print('Matched findings', findings, 'proofs', proofs, 'chains', chains,
          'sites', sites, 'operation schema origins', schemas)
    print('Matched', len(rust), dict(collections.Counter(c['action'] for c in cases)))


if __name__ == '__main__':
    main()
