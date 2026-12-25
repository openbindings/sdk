"""Require a fail-closed dependency policy and justified advisory-ID exceptions."""
import argparse
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CRATES_IO = 'https://github.com/rust-lang/crates.io-index'
ADVISORY_ID = re.compile(r'RUSTSEC-\d{4}-\d{4}')


def validate(config):
    if set(config) != {'advisories', 'licenses', 'sources'}:
        raise ValueError('deny.toml must contain the advisories, licenses and sources sections alone')
    advisories = config['advisories']
    if advisories.get('yanked') != 'deny' or advisories.get('disable-yank-checking', False):
        raise ValueError('Yanked versions must fail the advisory check')
    for entry in advisories.get('ignore', []):
        if not isinstance(entry, dict) or set(entry) != {'id', 'reason'}:
            raise ValueError('Every ignore needs an advisory ID and written reason')
        if not isinstance(entry['id'], str) or not ADVISORY_ID.fullmatch(entry['id']):
            raise ValueError('Every ignore must identify a RustSec advisory')
        if not isinstance(entry['reason'], str) or not entry['reason'].strip():
            raise ValueError('Every ignore needs a nonempty written reason')
    licenses = config['licenses']
    if set(licenses) != {'version', 'allow', 'private'} or not licenses['allow']:
        raise ValueError('Licenses must be an allowed list, without exceptions for single crates')
    sources = config['sources']
    if sources.get('unknown-registry') != 'deny' or sources.get('unknown-git') != 'deny':
        raise ValueError('Code from an unnamed registry or repository must fail')
    if sources.get('allow-registry') != [CRATES_IO] or sources.get('allow-git') != []:
        raise ValueError('Code must come from crates.io alone')


def self_test():
    exception = {'id': 'RUSTSEC-2026-0001', 'reason': 'The affected feature is unreachable.'}
    sound = {
        'advisories': {'yanked': 'deny', 'ignore': [exception]},
        'licenses': {'version': 2, 'allow': ['MIT'], 'private': {'ignore': True}},
        'sources': {'unknown-registry': 'deny', 'unknown-git': 'deny', 'allow-registry': [CRATES_IO], 'allow-git': []},
    }
    validate(sound)
    validate(sound | {'advisories': {'yanked': 'deny', 'ignore': []}})
    invalid = [
        {}, {'advisories': sound['advisories']}, sound | {'bans': {}},
        *(sound | {'advisories': advisories} for advisories in [
            {'yanked': 'warn'}, {'yanked': 'deny', 'disable-yank-checking': True},
            *({'yanked': 'deny', 'ignore': [entry]} for entry in [
                exception['id'], {'id': exception['id']},
                {**exception, 'id': 'some-crate@1.0.0'},
                {**exception, 'reason': ''}, {**exception, 'reason': '   '},
                {**exception, 'reason': None},
            ]),
        ]),
        *(sound | {'licenses': sound['licenses'] | change} for change in [
            {'allow': []}, {'exceptions': [{'crate': 'some-crate', 'allow': ['GPL-3.0']}]},
        ]),
        *(sound | {'sources': sound['sources'] | change} for change in [
            {'unknown-registry': 'warn'}, {'unknown-git': 'allow'},
            {'allow-registry': []}, {'allow-git': ['https://github.com/someone/fork']},
        ]),
    ]
    for config in invalid:
        try:
            validate(config)
        except ValueError:
            continue
        raise AssertionError(f'Accepted unsafe dependency policy: {config!r}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        self_test()
    with (ROOT / 'deny.toml').open('rb') as source:
        validate(tomllib.load(source))
    print('Dependency policy: yanked versions, other licenses and other sources denied; every exception has an ID and reason')


if __name__ == '__main__':
    main()
