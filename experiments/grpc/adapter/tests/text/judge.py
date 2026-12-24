"""Has protoc 33.4 judge the texts of case files, in place: python3 judge.py cases.txt ...

A line is a name, a text as a JSON string and, after judging, the hexadecimal of protoc's
descriptor set, or its complaint after an exclamation mark. For a new case, write the first
two and run this.
"""

import concurrent.futures
import json
import pathlib
import subprocess
import sys
import tempfile


def judge(text):
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        (folder / "content.proto").write_bytes(text.encode("utf-8", "surrogatepass"))
        run = subprocess.run(
            ["protoc", "--retain_options", f"-I{folder}", f"-o{folder}/set", "content.proto"],
            capture_output=True,
        )
        if run.returncode == 0:
            return (folder / "set").read_bytes().hex()
        said = run.stderr.decode(errors="replace").replace(f"{folder}/", "")
        return "!" + " ".join(said.split())


def main():
    assert subprocess.check_output(["protoc", "--version"]) == b"libprotoc 33.4\n"
    for path in map(pathlib.Path, sys.argv[1:]):
        cases = [line.split("\t")[:2] for line in path.read_text().splitlines()]
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            verdicts = list(pool.map(lambda case: judge(json.loads(case[1])), cases))
        lines = [f"{name}\t{text}\t{said}\n" for (name, text), said in zip(cases, verdicts)]
        path.write_text("".join(lines))
        refused = sum(said.startswith("!") for said in verdicts)
        print(f"{path}: {len(cases) - refused} taken, {refused} refused")


if __name__ == "__main__":
    main()
