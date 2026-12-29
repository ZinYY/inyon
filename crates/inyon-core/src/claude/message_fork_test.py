"""Exercise the same composed script that runs over the owning host connection."""
import json
from pathlib import Path
import tempfile
import unittest
import uuid


def helpers(*modules):
    here = Path(__file__).parent
    code = '\n'.join((here / p).read_text().split('if __name__')[0]
                     for p in (*modules, 'message_fork.py'))
    env = {'__name__': 'test'}
    exec(code, env)
    return env


class MessageForkTests(unittest.TestCase):
    def test_codex_duplicate_prompts_bound_inherited_segment(self):
        funcs = helpers('../agents/codex_history_read.py')
        turn = funcs['codex_turn']
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / 'sessions/2026/12/29'
            root.mkdir(parents=True)
            source = str(uuid.uuid4())
            path = root / ('rollout-' + source + '.jsonl')
            def row(kind, **payload):
                return (json.dumps(dict(type=kind, timestamp='stamp', payload=payload)) + '\n').encode()
            def prompt(key):
                return row('response_item', type='message', id=key, role='user', content=[{'text': 'San Diego sunset?'}])
            start = row('session_meta') + row('turn_context', turn_id='a') + prompt('first')
            path.write_bytes(start + row('turn_context', turn_id='b') + prompt('next') + prompt('steer'))
            self.assertEqual(turn(path, 'next', 'stamp'), 'b')
            data = dict(kind='codex', sessionId=source, transcript=str(path), ts='stamp')
            before = path.read_bytes()
            funcs['client'] = lambda *_: self.fail('preflight started a process')
            self.assertEqual(funcs['check'](dict(data, message='next')), {'canFork': True})
            blocked = funcs['check'](dict(data, message='steer'))
            self.assertFalse(blocked['canFork'])
            self.assertIn('first input', blocked['reason'])
            self.assertEqual(path.read_bytes(), before)
            with self.assertRaisesRegex(ValueError, 'first input'):
                turn(path, 'steer', 'stamp')
            child = root / 'rollout-child.jsonl'
            child.write_bytes(row('session_meta', history_base=dict(thread_id=source, end_byte_offset=len(start))))
            self.assertEqual(turn(child, 'first', 'stamp'), 'a')
            with self.assertRaises(ValueError):
                turn(child, 'next', 'stamp')

    def test_claude_immediate_parent_and_first_prompt(self):
        funcs = helpers('branch.py', 'claude_fork.py')
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'projects/san-diego/trip.jsonl'
            path.parent.mkdir(parents=True)
            rows = [dict(type=role, uuid=str(i), parentUuid=str(i-1) if i else None, message=dict(role=role, content='San Diego'))
                    for i,role in enumerate(['user','assistant','user','assistant'])]
            path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
            original = path.read_bytes()
            data = dict(kind='claude', transcript=str(path), sessionId='trip', windows=False, message='0')
            self.assertIsNone(funcs['resolve'](data))
            seen = []
            funcs['main'] = lambda data: seen.append(data['upToMessageId'])
            selected = dict(data, message='2')
            funcs['sdk_runtime'] = lambda: None
            self.assertEqual(funcs['check'](selected), {'canFork': True})
            self.assertEqual(seen, [])
            with self.assertRaises(SystemExit):
                funcs['claude'](selected, funcs['resolve'](selected))
            self.assertEqual(seen, ['1'])
            with self.assertRaises(ValueError):
                funcs['resolve'](dict(data, message='missing'))
            self.assertEqual(path.read_bytes(), original)

    def test_agy_rejects_reused_index(self):
        funcs = helpers('../agents/antigravity_timing.py')
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'brain/trip/.system_generated/logs/transcript_full.jsonl'
            path.parent.mkdir(parents=True)
            path.write_text(json.dumps(dict(step_index=0, type='USER_INPUT', created_at='2026-12-29T00:00:00Z'))+'\n')
            funcs['fork_prefix'] = lambda session: Path(tmp) / 'prefix'
            funcs['native_snapshot'] = lambda *_: ({0: 42}, None)
            data = dict(kind='antigravity', transcript=str(path), sessionId='trip', message='s0', ts='2026-12-29T00:00:00Z')
            self.assertFalse(funcs['check'](data)['canFork'])
            with self.assertRaises(ValueError):
                funcs['resolve'](data)
