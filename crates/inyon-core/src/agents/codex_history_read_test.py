import io
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

import codex_history_read as reader
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent.parent / 'claude'))
from transcript_slim import slim_line
reader.slim_line = slim_line


class CompressedHistoryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = pathlib.Path(self.temp.name) / "San Diego's history.jsonl.zst"

    def write(self, raw):
        executable = shutil.which('zstd') or '/opt/homebrew/bin/zstd'
        self.path.write_bytes(subprocess.check_output([executable, '-q', '-c'], input=raw))

    def test_kept_boundary_is_uncompressed_bytes_and_images_stay_local(self):
        header = b'{"type":"session_meta","payload":{"id":"park"}}\n'
        message = (json.dumps({'type': 'user', 'message': {'content': [
            {'type': 'text', 'text': 'San Diego 🌴'},
            {'type': 'image', 'source': {'type': 'base64', 'data': 'A' * 200000}}]}}, ensure_ascii=False) + '\n').encode()
        self.write(header + message + b'{"discarded":"after rewind"}\n')
        before = self.path.read_bytes()
        head = io.BytesIO(); reader.read_segment(str(self.path), 'head', head)
        self.assertEqual(head.getvalue(), header)
        output = io.BytesIO(); reader.read_segment(str(self.path), str(len(header + message)), output)
        rows = output.getvalue().split(b'\n')
        self.assertEqual(int(rows[0][1:]) + int(rows[2][1:]), len(header + message))
        self.assertIn('San Diego 🌴'.encode(), output.getvalue())
        self.assertNotIn(b'discarded', output.getvalue())
        self.assertLess(len(output.getvalue()), 1000)
        self.assertEqual(self.path.read_bytes(), before)

    def test_short_or_corrupt_source_is_not_a_complete_history(self):
        self.write(b'{"text":"Balboa Park"}\n')
        with self.assertRaises(EOFError):
            reader.read_segment(str(self.path), '100000', io.BytesIO())
        self.path.write_bytes(b'not a zstd frame')
        with self.assertRaises(EOFError):
            reader.read_segment(str(self.path), '10', io.BytesIO())

    def test_zero_boundary_does_not_replay_any_record(self):
        self.write(b'{"text":"Balboa Park"}\n')
        output = io.BytesIO(); reader.read_segment(str(self.path), '0', output)
        self.assertEqual(output.getvalue(), b'')


if __name__ == '__main__':
    unittest.main()
