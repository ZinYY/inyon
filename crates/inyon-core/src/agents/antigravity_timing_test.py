import datetime
import json
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

from antigravity_timing import decorate


def varint(value):
    out = bytearray()
    while value > 127:
        out.append((value & 127) | 128)
        value >>= 7
    return bytes(out) + bytes([value])


def stamp(field, seconds):
    value = b'\x08' + varint(seconds)
    return varint(field * 8 + 2) + varint(len(value)) + value


class TimingTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / 'conversation.db'
        self.start = 1796126400
        self.record = dict(step_index=3, type='PLANNER_RESPONSE', status='DONE',
                           created_at=datetime.datetime.fromtimestamp(self.start, datetime.timezone.utc).isoformat(),
                           content='Enjoy the San Diego waterfront.')

    def database(self, wal=False):
        conn = sqlite3.connect(self.path)
        if wal:
            conn.execute('PRAGMA journal_mode=WAL')
        conn.execute('CREATE TABLE steps(idx INTEGER PRIMARY KEY, status INTEGER, metadata BLOB)')
        conn.execute('INSERT INTO steps VALUES(?,?,?)', (3, 3, stamp(1, self.start) + stamp(8, self.start + 39)))
        conn.commit()
        return conn

    def test_reads_only_native_completion_and_leaves_database_unchanged(self):
        self.database().close()
        before = self.path.read_bytes()
        out = json.loads(decorate(json.dumps(self.record), self.path))
        self.assertEqual(out.pop('inyon_completed_at'), datetime.datetime.fromtimestamp(self.start + 39, datetime.timezone.utc).isoformat(timespec='milliseconds'))
        self.assertEqual(out, self.record)
        self.assertEqual(self.path.read_bytes(), before)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_reads_committed_wal_instead_of_stale_main_database(self):
        conn = self.database(wal=True)
        try:
            out = json.loads(decorate(json.dumps(self.record), self.path))
            self.assertIn('inyon_completed_at', out)
        finally:
            conn.close()

    def test_completed_background_task_is_reconciled_without_rewriting_its_original_record(self):
        self.database().close()
        task = dict(self.record, type='GENERIC', status='RUNNING',
                    content='Created At: now\nTool is running as a background task with task id: trip/task-3\n')
        out = json.loads(decorate(json.dumps(task), self.path))
        self.assertIn('inyon_task_completed_at', out)
        self.assertEqual(out['status'], 'RUNNING')
        self.assertEqual(out['content'], task['content'])
        # CLEARED is a compaction state, not proof of a task's outcome.
        conn = sqlite3.connect(self.path)
        try:
            for status in (2, 5, 99):
                conn.execute('UPDATE steps SET status=?', (status,)); conn.commit()
                self.assertEqual(decorate(json.dumps(task), self.path), json.dumps(task))
        finally:
            conn.close()

    def test_streaming_tools_and_users_do_not_query_database(self):
        with patch('antigravity_timing.completion', side_effect=AssertionError('unexpected query')):
            for extra in [dict(status='RUNNING'), dict(type='USER_INPUT'), dict(tool_calls=[{'name':'search_web'}]), dict(content='')]:
                line = json.dumps(dict(self.record, **extra))
                self.assertEqual(decorate(line, self.path), line)

    def test_unknown_missing_corrupt_and_rewound_data_preserve_text(self):
        line = json.dumps(self.record)
        self.assertEqual(decorate(line, self.path), line)
        self.assertFalse(self.path.exists())
        conn = self.database()
        try:
            for status, metadata in [(2, stamp(1, self.start) + stamp(8, self.start + 10)),
                                     (3, stamp(1, self.start - 10) + stamp(8, self.start + 10)),
                                     (3, stamp(1, self.start) + stamp(8, self.start - 1)),
                                     (3, b'\x42\x7fbroken'), (3, b'')]:
                conn.execute('UPDATE steps SET status=?,metadata=?', (status, metadata)); conn.commit()
                self.assertEqual(decorate(line, self.path), line)
            for malformed in ['{', 'null', '[]', '42']:
                self.assertEqual(decorate(malformed, self.path), malformed)
        finally:
            conn.close()


if __name__ == '__main__':
    unittest.main()
