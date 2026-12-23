import datetime
import json
from pathlib import Path
import sqlite3
import tempfile
import subprocess
import sys
import threading
import queue
import unittest
from unittest.mock import patch

from antigravity_timing import decorate, open_checkpoint, read_batch, native_snapshot, native_update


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


class FramedTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / 'brain' / 'test' / '.system_generated' / 'logs' / 'transcript_full.jsonl'
        self.path.parent.mkdir(parents=True)
        self.path.write_bytes(b'')
        self.database = Path(self.tmp.name) / 'missing.db'

    def record(self, idx, text='San Diego waterfront'):
        return dict(step_index=idx, type='USER_INPUT', content=text, created_at='2026-12-21T12:00:00Z')

    def append(self, record):
        with self.path.open('ab') as f:
            f.write((json.dumps(record) + '\n').encode())

    def batch(self, cursor=None):
        file, digest, resumed = open_checkpoint(self.path, cursor)
        try:
            records, checkpoint = read_batch(file, digest, self.database)
            return records, checkpoint, resumed
        finally:
            file.close()

    def test_resume_sends_no_old_records_and_only_final_step_versions(self):
        self.append(self.record(0))
        self.append(self.record(1, 'Draft'))
        self.append(self.record(1, 'Final Balboa Park recommendation'))
        records, cursor, resumed = self.batch()
        self.assertFalse(resumed)
        self.assertEqual(len(records), 2)
        self.assertEqual(records[-1]['content'], 'Final Balboa Park recommendation')
        records, same, resumed = self.batch(cursor)
        self.assertTrue(resumed)
        self.assertEqual(records, [])
        self.assertEqual(cursor, same)
        self.append(self.record(2))
        records, _, resumed = self.batch(cursor)
        self.assertTrue(resumed)
        self.assertEqual([r['step_index'] for r in records], [2])

    def test_appended_rewind_removes_old_suffix_and_preserves_boundary(self):
        for idx in range(4):
            self.append(self.record(idx, 'Old San Diego stop ' + str(idx)))
        replacement = dict(self.record(1, 'New Coronado plan'), created_at='2026-12-21T12:05:00Z')
        self.append(replacement)
        self.append(dict(self.record(2, 'New Balboa Park plan'), created_at='2026-12-21T12:06:00Z'))
        self.append(dict(replacement, content='Updated Coronado plan'))
        self.append(self.record(3, 'Abandoned late result'))
        records, cursor, _ = self.batch()
        self.assertEqual([r['step_index'] for r in records], [0, 1, 2])
        self.assertTrue(records[1]['inyon_rewind'])
        self.assertEqual(records[1]['content'], 'Updated Coronado plan')
        self.assertFalse(any('Abandoned' in r['content'] for r in records))
        # Reopening the same checkpoint is an empty delta, not another history replay.
        self.assertEqual(self.batch(cursor)[0], [])
        self.append(dict(self.record(0, 'Another San Diego plan'), created_at='2026-12-21T12:10:00Z'))
        self.assertEqual(len(self.batch()[0]), 1)

    def test_rewind_in_a_new_batch_keeps_creation_time_for_hub_reconciliation(self):
        for idx in range(3):
            self.append(self.record(idx))
        _, cursor, _ = self.batch()
        self.append(dict(self.record(1, 'New La Jolla plan'), created_at='2026-12-21T12:05:00Z'))
        records, _, resumed = self.batch(cursor)
        self.assertTrue(resumed)
        self.assertEqual(len(records), 1)
        self.assertEqual(records[0]['step_index'], 1)
        self.assertEqual(records[0]['created_at'], '2026-12-21T12:05:00Z')
        # Cold and incremental reads both end at the same native branch.
        self.assertEqual([r['step_index'] for r in self.batch()[0]], [0, 1])

    def native_db(self, count=4, wal=False):
        self.database = self.path.parents[4] / 'conversations' / 'test.db'
        self.database.parent.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(self.database)
        if wal:
            conn.execute('PRAGMA journal_mode=WAL')
        conn.execute('CREATE TABLE steps(idx INTEGER PRIMARY KEY, status INTEGER, metadata BLOB)')
        created = int(datetime.datetime(2026, 12, 21, 12, tzinfo=datetime.timezone.utc).timestamp())
        for idx in range(count):
            conn.execute('INSERT INTO steps VALUES(?,?,?)', (idx, 3, stamp(1, created)))
        conn.commit()
        return conn, created

    def test_database_only_rewind_emits_small_atomic_update_and_survives_resume(self):
        conn, _ = self.native_db()
        self.addCleanup(conn.close)
        for idx in range(4):
            self.append(self.record(idx, 'San Diego stop ' + str(idx)))
        original = self.path.read_bytes()
        proc, messages = self.start()
        initial = self.ready(messages)
        cursor = initial[-1]['cursor']
        native = next(r for r in initial if r.get('inyon_agy') == 'native')
        self.assertTrue(native['replace'])
        self.assertEqual(native['max'], 3)
        conn.execute('DELETE FROM steps WHERE idx > 1'); conn.commit()
        delta = self.ready(messages)
        self.assertEqual(delta, [{'inyon_agy':'native','replace':False,'max':1,'steps':[]}, {'inyon_agy':'ready','cursor':cursor}])
        self.assertEqual(self.path.read_bytes(), original)
        # An idle database emits neither repeat snapshots nor repeated notifications.
        with self.assertRaises(queue.Empty): messages.get(timeout=0.8)
        proc.stdin.close(); self.assertEqual(proc.wait(timeout=3), 0)
        _, fresh = self.start(cursor)
        reopened = self.ready(fresh)
        self.assertEqual(reopened[0], {'inyon_agy':'begin'})
        current = next(r for r in reopened if r.get('inyon_agy') == 'native')
        self.assertTrue(current['replace'])
        self.assertEqual(current['max'], 1)
        self.assertEqual(len(current['steps']), 2)
        self.assertFalse(any('step_index' in r for r in reopened))

    def test_native_views_handle_wal_empty_and_fast_rewind_regrowth(self):
        conn, created = self.native_db(wal=True)
        self.addCleanup(conn.close)
        old, _ = native_snapshot(self.database, None)
        # A rewind and regrowth can happen between polls, even above the old maximum.
        conn.execute('DELETE FROM steps WHERE idx >= 1')
        for idx in range(1, 6):
            conn.execute('INSERT INTO steps VALUES(?,?,?)', (idx,3,stamp(1,created+60)))
        conn.commit()
        new, _ = native_snapshot(self.database, old)
        self.assertEqual(new, {0:created, **{i:created+60 for i in range(1,6)}})
        frame = native_update(old, new)
        self.assertEqual(len(frame['steps']), 5)
        self.assertEqual(frame['max'], 5)
        # Ordinary metadata/status updates need not transmit any native state.
        conn.execute('UPDATE steps SET status=2 WHERE idx=5'); conn.commit()
        same, _ = native_snapshot(self.database, new)
        self.assertIsNone(native_update(new, same))
        conn.execute('DELETE FROM steps'); conn.commit()
        empty, _ = native_snapshot(self.database, same)
        self.assertEqual(native_update(same, empty), {'inyon_agy':'native','replace':False,'max':-1,'steps':[]})

    def test_native_metadata_reads_do_not_write_or_treat_unavailable_as_empty(self):
        conn, _ = self.native_db(); conn.close()
        before = self.database.read_bytes()
        expected = list(self.database.parent.iterdir())
        native, _ = native_snapshot(self.database, None)
        self.assertEqual(len(native), 4)
        self.assertEqual(self.database.read_bytes(), before)
        self.assertEqual(list(self.database.parent.iterdir()), expected)
        self.assertIsNone(native_snapshot(self.database.with_name('missing.db'), native))

    def test_partial_unicode_line_is_not_committed_until_complete(self):
        self.append(self.record(0))
        _, cursor, _ = self.batch()
        raw = (json.dumps(self.record(1, 'San Diego ☀'), ensure_ascii=False) + '\n').encode()
        with self.path.open('ab') as f:
            f.write(raw[:-3])
        records, partial, _ = self.batch(cursor)
        self.assertEqual(records, [])
        self.assertEqual(cursor, partial)
        with self.path.open('ab') as f:
            f.write(raw[-3:])
        records, _, resumed = self.batch(partial)
        self.assertTrue(resumed)
        self.assertEqual(records[0]['content'], 'San Diego ☀')

    def test_rewrites_and_invalid_checkpoints_require_a_reset(self):
        self.append(self.record(0))
        original = self.path.read_bytes()
        _, cursor, _ = self.batch()
        for replacement in [b'', original.replace(b'waterfront', b'water-front'), original.replace(b'waterfront', b'waterfalls')]:
            self.path.write_bytes(replacement)
            _, _, resumed = self.batch(cursor)
            self.assertFalse(resumed)
        self.path.write_bytes(original)
        for bad in [dict(cursor, offset=-1), dict(cursor, offset=True), dict(cursor, offset=3), dict(cursor, sha256='bad'), dict(cursor, ino=-1)]:
            self.assertFalse(self.batch(bad)[2])
        replacement = self.path.with_suffix('.replacement')
        replacement.write_bytes(original)
        replacement.replace(self.path)
        self.assertFalse(self.batch(cursor)[2])

    def start(self, cursor=None):
        command = [sys.executable, '-u', str(Path(__file__).with_name('antigravity_timing.py')), str(self.path), '--framed', json.dumps(cursor)]
        proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        def cleanup():
            if proc.poll() is None:
                proc.stdin.close()
                try: proc.wait(timeout=3)
                except subprocess.TimeoutExpired: proc.kill(); proc.wait()
            proc.stdout.close(); proc.stderr.close()
        self.addCleanup(cleanup)
        messages = queue.Queue()
        def read():
            for line in proc.stdout:
                messages.put(json.loads(line))
        threading.Thread(target=read, daemon=True).start()
        return proc, messages

    def ready(self, messages):
        result = []
        while True:
            record = messages.get(timeout=5)
            result.append(record)
            if record.get('inyon_agy') == 'ready':
                return result

    def test_live_stream_commits_complete_batches_replaces_files_and_stops_on_disconnect(self):
        self.append(self.record(0))
        proc, messages = self.start()
        first = self.ready(messages)
        self.assertEqual(first[0], {'inyon_agy':'reset'})
        self.assertEqual(first[-1]['cursor']['offset'], self.path.stat().st_size)
        self.append(self.record(1, 'Visit Coronado'))
        delta = self.ready(messages)
        self.assertEqual([r['step_index'] for r in delta if 'step_index' in r], [1])
        # An in-place rewrite may grow beyond the old offset: still replace, never append.
        self.path.write_text(json.dumps(self.record(0, 'Replacement ' * 100)) + '\n')
        replaced = self.ready(messages)
        self.assertEqual(replaced[0], {'inyon_agy':'reset'})
        self.assertEqual([r['step_index'] for r in replaced if 'step_index' in r], [0])
        proc.stdin.close()
        self.assertEqual(proc.wait(timeout=3), 0)

    def test_concurrent_rewrite_is_discarded_before_any_batch_is_published(self):
        self.append(self.record(0, 'Old San Diego trip'))
        file, digest, _ = open_checkpoint(self.path, None)
        try:
            def rewrite(line, database):
                self.path.write_text(json.dumps(self.record(0, 'New Coronado trip')) + '\n')
                return line
            with patch('antigravity_timing.decorate', side_effect=rewrite):
                with self.assertRaisesRegex(ValueError, 'changed|short'):
                    read_batch(file, digest, self.database)
        finally:
            file.close()
        records, _, _ = self.batch()
        self.assertEqual(records[0]['content'], 'New Coronado trip')

    def test_fresh_stream_accepts_checkpoint_without_replaying_history(self):
        for i in range(300):
            self.append(self.record(i, 'San Diego ' * 100))
        _, cursor, _ = self.batch()
        proc, messages = self.start(cursor)
        frames = self.ready(messages)
        self.assertEqual(len(frames), 2)
        self.assertEqual(frames[0], {'inyon_agy':'begin'})
        self.assertEqual(frames[-1]['cursor'], cursor)
        proc.stdin.close()
        self.assertEqual(proc.wait(timeout=3), 0)


if __name__ == '__main__':
    unittest.main()
