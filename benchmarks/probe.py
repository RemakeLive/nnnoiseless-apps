"""Drive a persistent platform_probe process with independent mono files."""
from contextlib import contextmanager
from pathlib import Path
import struct
import subprocess

import numpy as np

ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def probe(name):
    with subprocess.Popen([ROOT / 'benchmarks/probes/target/release/platform_probe', name],
                          cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        def run(samples):
            process.stdin.write(struct.pack('<I', len(samples)))
            process.stdin.write(samples.astype('<f4').tobytes())
            process.stdin.flush()
            ns, = struct.unpack('<Q', process.stdout.read(8))
            output = np.frombuffer(process.stdout.read(4 * len(samples)), '<f4')
            if len(output) != len(samples) or not np.isfinite(output).all():
                raise ValueError('Incomplete or invalid output from ' + name)
            return output, ns / 1e6

        try:
            yield process.pid, run
        finally:
            process.stdin.close()
            if process.wait() != 0:
                raise RuntimeError(name + ' failed')
