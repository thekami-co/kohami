import os
from pathlib import Path
import tempfile
import unittest

from build_common import runtime_fingerprint


class RuntimeFingerprintTests(unittest.TestCase):
    def test_rebuilds_are_stable_but_runtime_inputs_change_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "requirements.txt"
            worker = Path(tmp) / "worker.py"
            lock.write_bytes(b"engine==1\n")
            worker.write_bytes(b"import engine\n")
            original = runtime_fingerprint("3.11.18", lock, worker)
            os.utime(worker, (1000, 1000))
            lock.write_bytes(b"engine==1\r\n")
            self.assertEqual(runtime_fingerprint("3.11.18", lock, worker), original)
            self.assertNotEqual(runtime_fingerprint("3.11.19", lock, worker), original)
            lock.write_bytes(b"engine==2\n")
            self.assertNotEqual(runtime_fingerprint("3.11.18", lock, worker), original)
            lock.write_bytes(b"engine==1\n")
            worker.write_bytes(b"import engine as e\n")
            self.assertNotEqual(runtime_fingerprint("3.11.18", lock, worker), original)
