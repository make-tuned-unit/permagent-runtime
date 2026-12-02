#!/usr/bin/env python3
"""Run the fixed local SmolLM2 two-rank fixture with timeout and cleanup."""

from __future__ import annotations

import json
import hashlib
import os
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
TIMEOUT_SECONDS = 120
OUTPUT = ROOT / 'docs/research/mesh-split-bench/pretrained/smollm2-135m-2rank-shard-only.jsonl'


def main() -> int:
    if len(sys.argv) != 1:
        print('This fixture accepts no arguments.', file=sys.stderr)
        return 2
    directory = os.environ.get('PERMAGENT_MLX_BENCH_DIR')
    if not directory:
        print('Set PERMAGENT_MLX_BENCH_DIR to the directory containing venv/ and model/.', file=sys.stderr)
        return 2
    prefix = Path(directory).expanduser().resolve()
    launcher = prefix / 'venv/bin/mlx.launch'
    python = prefix / 'venv/bin/python'
    model = prefix / 'model'
    script = ROOT / 'docs/research/mesh-split-bench/pretrained/split_pretrained.py'
    if not launcher.is_file() or not python.is_file() or not (model / 'config.json').is_file():
        print('The isolated venv or pinned local model is incomplete.', file=sys.stderr)
        return 2
    environment = dict(os.environ)
    environment.update({
        'MESH_PRETRAINED_MODEL_DIR': str(model),
        'HF_HUB_OFFLINE': '1',
        'TRANSFORMERS_OFFLINE': '1',
        'TOKENIZERS_PARALLELISM': 'false',
    })
    with tempfile.TemporaryDirectory(prefix='mesh-split-reference-', dir=prefix) as scratch:
        scratch_path = Path(scratch)
        reference_path = scratch_path / 'upstream-reference.json'
        manifest_path = scratch_path / 'trusted-shard-manifest.json'
        reference_command = [
            str(python), str(script), '--prepare-reference',
            '--reference-output', str(reference_path), '--manifest-output', str(manifest_path),
        ]
        reference = subprocess.run(reference_command, cwd=ROOT, env=environment, text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   timeout=TIMEOUT_SECONDS)
        if reference.returncode != 0:
            print(reference.stdout, file=sys.stderr)
            print(reference.stderr, file=sys.stderr)
            return reference.returncode
        if not reference_path.is_file() or not manifest_path.is_file():
            print('Reference process did not produce its verified baseline and shard manifest.', file=sys.stderr)
            print(reference.stdout, file=sys.stderr)
            return 1
        manifest_sha = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        reference_receipt = json.loads(reference_path.read_text())
        if (reference_receipt.get('manifestSha256') != manifest_sha
                or reference_receipt.get('weightHashPasses') != 1
                or reference_receipt.get('weightHashBytesRead') != 269060381
                or set(reference_receipt.get('prompts', {})) != {
                    'What is 2 + 2? Answer with one number.',
                    'Complete this sentence: A rainbow has colors such as red, orange, yellow, green, blue, and __.',
                    'In one short sentence, explain what a telescope does.',
                }):
            print('Reference receipt failed the pinned model/manifest/prompt boundary.', file=sys.stderr)
            print(reference.stdout, file=sys.stderr)
            return 1

        command = [
            str(launcher), '--hosts', '127.0.0.1', '--repeat-hosts', '2', '--backend', 'ring',
            '--starting-port', '36740', '--cwd', str(ROOT), '--python', str(python), '--', str(script),
            '--reference', str(reference_path), '--manifest', str(manifest_path), '--manifest-sha256', manifest_sha,
        ]
        process = subprocess.Popen(command, cwd=ROOT, env=environment, text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        try:
            stdout, stderr = process.communicate(timeout=TIMEOUT_SECONDS)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                stdout, stderr = process.communicate(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate()
            print(f'Fixture timed out after {TIMEOUT_SECONDS}s and its process group was stopped.', file=sys.stderr)
            if stdout:
                print(stdout, file=sys.stderr)
            if stderr:
                print(stderr, file=sys.stderr)
            return 124
        if process.returncode != 0:
            print(stdout, file=sys.stderr)
            print(stderr, file=sys.stderr)
            return process.returncode
    records = []
    for line in stdout.splitlines():
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if item.get('kind') in {'pretrained_split_benchmark', 'pretrained_split_worker_memory'}:
            records.append(item)
    primary = [item for item in records if item['kind'] == 'pretrained_split_benchmark']
    workers = [item for item in records if item['kind'] == 'pretrained_split_worker_memory']
    if len(primary) != 1 or len(workers) != 1 or workers[0].get('rank') != 1:
        print('Expected exactly one benchmark record and one rank-1 memory record.', file=sys.stderr)
        print(stdout, file=sys.stderr)
        print(stderr, file=sys.stderr)
        return 1
    if primary[0].get('measurements', {}).get('allPromptsExactGreedyMatch') is not True:
        print('The distributed output did not match the upstream greedy reference.', file=sys.stderr)
        print(stdout, file=sys.stderr)
        return 1
    primary[0]['partition']['rank1StageLoadReceipt'] = workers[0].get('load')
    records.insert(0, {
        'kind': 'pretrained_split_reference_summary',
        'manifestSha256': manifest_sha,
        'weightHashPasses': reference_receipt['weightHashPasses'],
        'weightHashBytesRead': reference_receipt['weightHashBytesRead'],
        'referenceProcessPeakRssMb': reference_receipt['serialReferencePeakMemory']['processPeakRssMb'],
        'promptCount': len(reference_receipt['prompts']),
        'allSerialRunsStable': True,
    })
    OUTPUT.write_text(''.join(json.dumps(item, sort_keys=True) + '\n' for item in records))
    print(json.dumps({
        'receipt': str(OUTPUT.relative_to(ROOT)),
        'benchmarkRecords': len(primary),
        'workerMemoryRecords': len(workers),
        'exactGreedyMatch': True,
        'exitCode': process.returncode,
        'stderrBytes': len(stderr.encode()),
    }, sort_keys=True))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
