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
            self.assertEqual(funcs['check'](dict(data, message='next')), {'canFork': True, 'canRewind': True})
            batch = funcs['check'](dict(data, message='first', inputIndices=[0, 1, 2],
                                        also=[['steer', 'stamp'], ['next', 'stamp']]))
            self.assertEqual(batch['available'], [True, False, True])
            self.assertEqual(batch['rewindable'], [True, False, True])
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
            selected = dict(data, message='2', ts='')
            funcs['sdk_runtime'] = lambda: None
            self.assertEqual(funcs['check'](selected), {'canFork': True, 'canRewind': True})
            def missing_sdk():
                raise ValueError('SDK unavailable')
            funcs['sdk_runtime'] = missing_sdk
            self.assertTrue(funcs['check'](selected)['canRewind'])
            self.assertFalse(funcs['check'](selected)['canFork'])
            self.assertFalse(funcs['check'](dict(selected, ts='stale'))['canRewind'])
            self.assertEqual(funcs['check'](dict(selected, inputIndices=[0]))['rewindable'], [True])
            funcs['sdk_runtime'] = lambda: None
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

    def test_codex_reply_requires_exact_completed_turn(self):
        funcs = helpers('../agents/codex_history_read.py')
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'sessions/rollout-trip.jsonl'
            path.parent.mkdir()
            def row(kind, **payload):
                return json.dumps(dict(type=kind, timestamp='stamp', payload=payload)) + '\n'
            def reply(key, phase='final_answer'):
                return row('response_item', type='message', id=key, role='assistant', phase=phase)
            path.write_text(row('session_meta') + row('turn_context', turn_id='a') +
                            reply('mid', 'commentary') + reply('done') +
                            row('event_msg', type='task_complete', turn_id='a') +
                            row('turn_context', turn_id='b') + reply('aborted') +
                            row('event_msg', type='turn_aborted', turn_id='b') +
                            row('turn_context', turn_id='c') + reply('live'))
            data = dict(kind='codex', sessionId='trip', transcript=str(path), afterReply=True, ts='stamp', message='done')
            self.assertEqual(funcs['check'](dict(data, also=[['mid','stamp'], ['aborted','stamp'], ['live','stamp'], ['done','stale']])),
                             {'available': [True, False, False, False, False]})
            self.assertEqual(funcs['resolve'](data), 'a')
            with self.assertRaises(ValueError):
                funcs['resolve'](dict(data, message='live'))

    def test_claude_reply_uses_last_visible_block_and_not_an_open_tool(self):
        funcs = helpers('branch.py', 'claude_fork.py')
        funcs['sdk_runtime'] = lambda: None
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'projects/san-diego/trip.jsonl'
            path.parent.mkdir(parents=True)
            blocks = [dict(type='thinking', thinking='parks'), dict(type='text', text='Balboa Park')]
            rows = [dict(uuid='u', parentUuid=None, timestamp='start', type='user', message=dict(role='user',content='San Diego?')),
                    dict(uuid='a', parentUuid='u', type='assistant', timestamp='stamp', message=dict(role='assistant',content=blocks)),
                    dict(uuid='b', parentUuid='a', type='assistant', timestamp='stamp',
                         message=dict(role='assistant',content=blocks, stop_reason='tool_use'))]
            path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
            data = dict(kind='claude', transcript=str(path), sessionId='trip', windows=False, afterReply=True, ts='stamp', message='a:1')
            self.assertEqual(funcs['check'](dict(data, also=[['a:0','stamp'], ['b:1','stamp'], ['a:1','old']])),
                             {'available': [True, False, False, False]})
            self.assertEqual(funcs['resolve'](data), 'a')
            self.assertEqual(funcs['check'](dict(data, inputIndices=[1,2], also=[['u','start'], ['gone','start']])),
                             {'available': [True, True, False], 'rewindable': [False, True, False]})

    def test_agy_reply_needs_done_and_matching_native_identity(self):
        funcs = helpers('../agents/antigravity_timing.py')
        stamp = '2026-12-29T00:00:00Z'
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'brain/trip/.system_generated/logs/transcript_full.jsonl'
            path.parent.mkdir(parents=True)
            records = [dict(step_index=n, type='PLANNER_RESPONSE', status='DONE', created_at=stamp, content='San Diego') for n in range(4)]
            records[1]['tool_calls'] = [{'name':'search'}]
            records[2]['status'] = 'RUNNING'
            path.write_text(''.join(json.dumps(row) + '\n' for row in records))
            funcs['fork_prefix'] = lambda session: Path(tmp) / 'prefix'
            funcs['native_snapshot'] = lambda *_: ({n: int(funcs['record_time'](r)) for n,r in enumerate(records[:3])}, None)
            data = dict(kind='antigravity', transcript=str(path), sessionId='trip', afterReply=True, ts=stamp, message='s0:x')
            self.assertEqual(funcs['check'](dict(data, also=[['s1:x',stamp], ['s2:x',stamp], ['s3:x',stamp]])),
                             {'available': [True, False, False, False]})
            self.assertEqual(funcs['resolve'](data)[-1], 0)

    def test_agy_never_forks_across_gaps_or_an_unfinished_response(self):
        funcs = helpers('../agents/antigravity_timing.py')
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'brain/trip/.system_generated/logs/transcript_full.jsonl'
            path.parent.mkdir(parents=True)
            rows = [dict(step_index=i, type=kind, created_at=f'2026-12-29T00:00:0{i}Z', status='DONE', content='San Diego')
                    for i, kind in enumerate(('USER_INPUT', 'PLANNER_RESPONSE', 'USER_INPUT'))]
            funcs['fork_prefix'] = lambda session: Path(tmp) / 'prefix'
            funcs['native_snapshot'] = lambda *_: ({i: int(funcs['record_time'](r)) for i,r in enumerate(rows)}, None)
            data = dict(kind='antigravity', transcript=str(path), sessionId='trip', ts=rows[2]['created_at'], message='s2')
            def check(history, allowed):
                path.write_text(''.join(json.dumps(r) + '\n' for r in history))
                self.assertEqual(funcs['check'](data)['canFork'], allowed)
                self.assertEqual(funcs['check'](dict(data, inputIndices=[0]))['available'], [allowed])
                if allowed:
                    self.assertEqual(funcs['resolve'](data)[-1], 1)
                else:
                    with self.assertRaises(ValueError):
                        funcs['resolve'](data)
            check(rows, True)
            check(rows[2:], False)
            check([rows[0], rows[2]], False)
            for change in (dict(status='RUNNING'), dict(content=' '), dict(tool_calls=[{'name':'local_time'}])):
                check([rows[0], dict(rows[1], **change), rows[2]], False)
            funcs['fork_prefix']('trip').write_text(''.join(json.dumps(r) + '\n' for r in rows[:2]))
            check(rows[2:], True)

    def test_mixed_footers_share_one_read_and_match_user_menu(self):
        funcs = helpers('../agents/antigravity_timing.py')
        reads = []
        def history(data):
            reads.append(True)
            return None, records, None
        funcs['agy_history'] = history
        records = {i: dict(type=kind, created_at='stamp', status='DONE', content='Balboa Park')
                   for i,kind in enumerate(('USER_INPUT','PLANNER_RESPONSE','USER_INPUT','USER_INPUT'))}
        data = dict(kind='antigravity', sessionId='trip', transcript='unused', ts='stamp')
        ids = ['s0', 's1:x', 's2', 's3']
        batch = funcs['check'](dict(data, message=ids[0], inputIndices=[0,2,3], also=[[k,'stamp'] for k in ids[1:]]))
        self.assertEqual(reads, [True])
        self.assertEqual(batch['available'], [True,True,True,False])
        for i in (0,2,3):
            self.assertEqual(batch['available'][i], funcs['check'](dict(data,message=ids[i]))['canFork'])
