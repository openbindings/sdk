#!/usr/bin/env python3
"""merge.py CASES CPP GO: each case with what the two oracles said, reasons dropped."""
import sys

cases = [line for line in open(sys.argv[1]).read().split("\n") if line and line[0] != "#"]
answers = [open(path).read().rstrip("\n").split("\n") for path in sys.argv[2:4]]
assert all(len(given) == len(cases) for given in answers), [len(cases), *map(len, answers)]
for case, *given in zip(cases, *answers):
    kept = [text.split("\t", 1)[1] if text.startswith("ok\t") else text.split("\t")[0] for text in given]
    print(case, *kept, sep="\t")
