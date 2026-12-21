import argparse
import json
import os
from pathlib import Path

from retrieval import run
from scoring import require


def combine(labels_path, original, inputs, binary, output, reverse):
    labels = json.loads(labels_path.read_bytes())
    old = {row['i']: row for row in map(json.loads, original.read_bytes().splitlines())}
    require(len(old) == len(labels) == 500, 'incomplete paired data')
    changed = [x['i'] for x in labels if old[x['i']]['input_hash'] != x['input_hash']]
    if reverse:
        changed.reverse()
    require(len(changed) == 76, 'unexpected number of affected cases')
    fresh = output.with_suffix('.affected')
    run(binary, inputs, fresh, changed, 4)
    for row in map(json.loads, fresh.read_bytes().splitlines()):
        old[row['i']] = row
    with output.open('x') as sink:
        for item in labels:
            row = old[item['i']]
            require(row['input_hash'] == item['input_hash'], 'pair mismatch')
            print(json.dumps(row), file=sink)


if __name__ == '__main__':
    os.umask(0o077)
    ap = argparse.ArgumentParser()
    for name in ('labels_path', 'original', 'inputs', 'binary', 'output'):
        ap.add_argument(name, type=Path)
    ap.add_argument('--reverse', action='store_true')
    combine(**vars(ap.parse_args()))
