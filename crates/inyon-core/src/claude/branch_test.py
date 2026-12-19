import json
import unittest
from branch import index, RequestHistory


def line(uid, parent, **extra):
    return (json.dumps({'type': 'user', 'uuid': uid, 'parentUuid': parent, **extra}, ensure_ascii=False) + '\n').encode()


def missing_answer_records():
    stamp = lambda s: f'2026-01-01T00:00:{s:02d}Z'
    native = lambda uid, parent, **kw: line(uid, parent, sessionId='san-diego-session', **kw)
    records = [native('question', None, timestamp=stamp(0), message={'content': 'Where can I walk in San Diego?'}),
               native('call', 'question', type='assistant', timestamp=stamp(1), message={'content': [{'type':'tool_use', 'id':'walk-tool'}]}),
               native('result', 'call', timestamp=stamp(2), message={'content': [{'type':'tool_result', 'tool_use_id':'walk-tool'}]}),
               native('stop', 'missing-answer', type='system', subtype='stop_hook_summary', timestamp=stamp(3)),
               native('end', 'stop', type='system', subtype='turn_duration', timestamp=stamp(3)),
               native('next-question', 'end', timestamp=stamp(5), message={'content': 'And where can I see the sunset?'})]
    blob = lambda key, role, content: {'type':'api-request-blob','sessionId':'san-diego-session','hash':key,'message':{'role':role,'content':content}}
    snapshots = [blob('tool', 'user', [{'type':'tool_result','tool_use_id':'walk-tool'}]),
                 blob('reply', 'assistant', [{'type':'thinking','thinking':'private internal text'},
                                             {'type':'text','text':'**Balboa Park** is a good place for a walk.\n\nBring water.'}]),
                 blob('prompt', 'user', [{'type':'text','text':'And where can I see the sunset?'}]),
                 {'type':'api-request','sessionId':'san-diego-session','timestamp':stamp(6),'keep':0,'tail':['tool','reply','prompt']}]
    return records, snapshots


def encode(rows):
    return [(json.dumps(row)+'\n').encode() for row in rows]


class BranchTests(unittest.TestCase):
    def test_missing_final_answer_uses_exact_native_snapshot_and_completion_identity(self):
        records, snapshots = missing_answer_records()
        result = index(records + encode(snapshots), windows_psmux=True)
        answer = result['prefixes']['stop']
        self.assertEqual(answer['uuid'], 'missing-answer')
        self.assertEqual(answer['timestamp'], '2026-01-01T00:00:03Z')
        self.assertEqual(answer['message']['content'], [{'type':'text','text':'**Balboa Park** is a good place for a walk.\n\nBring water.'}])
        self.assertNotIn('private internal', json.dumps(result))
        self.assertNotIn('api-request', json.dumps(result))
        self.assertFalse(result['completion_pending'])
        pending = index(records[:5], windows_psmux=True)
        self.assertTrue(pending['completion_pending'])
        self.assertNotEqual(pending['signature'], result['signature'])
        self.assertFalse(index(records + encode(snapshots))['prefixes'], 'other platforms unchanged')

    def test_snapshot_recovery_rejects_unmatched_or_untrusted_context(self):
        records, source = missing_answer_records()
        mutations = [lambda s: s[0]['message']['content'][0].update(tool_use_id='another-tool'),
                     lambda s: s[2]['message']['content'][0].update(text='Another question'),
                     lambda s: s[1].update(sessionId='other-session'),
                     lambda s: s[-1].update(sessionId='other-session'),
                     lambda s: s[-1].update(timestamp='2025-01-01T00:00:00Z'),
                     lambda s: s[1]['message']['content'].append({'type':'tool_use','id':'still-working'}),
                     lambda s: s[-1].update(keep=100),
                     lambda s: s[-1].update(tail=['unknown','reply','prompt'])]
        for mutate in mutations:
            snapshots = json.loads(json.dumps(source))
            mutate(snapshots)
            self.assertFalse(index(records + encode(snapshots), windows_psmux=True)['prefixes'])
        # A failed attempt doesn't rescan the whole transcript on every tool request.
        snapshots = source[:-1] + [dict(source[-1], tail=['unknown','reply','prompt'])]
        self.assertFalse(index(records + encode(snapshots), windows_psmux=True)['completion_pending'])
        unrelated = records[:-1] + [line('next-question','question',sessionId='san-diego-session',timestamp='2026-01-01T00:00:05Z',message={'content':'And where can I see the sunset?'})]
        self.assertFalse(index(unrelated + encode(source), windows_psmux=True)['prefixes'])

    def test_native_late_record_rewind_and_ambiguous_snapshot_prevent_duplicate_recovery(self):
        records, snapshots = missing_answer_records()
        raw = records + encode(snapshots)
        late = line('missing-answer','result',type='assistant',message={'content':[{'type':'text','text':'Native answer.'}]})
        self.assertFalse(index(raw+[late],windows_psmux=True)['prefixes'])
        self.assertFalse(index(raw+[line('rewound','question')],windows_psmux=True)['prefixes'])
        other = json.loads(json.dumps(snapshots))
        other[1]['message']['content'][1]['text'] = 'Conflicting answer.'
        self.assertFalse(index(raw+encode(other),windows_psmux=True)['prefixes'])
        self.assertEqual(index(raw+encode(snapshots),windows_psmux=True)['prefixes'],index(raw,windows_psmux=True)['prefixes'])

    def test_native_request_keep_tail_is_incremental_and_projection_is_bounded(self):
        records, snapshots = missing_answer_records()
        first = dict(snapshots[-1], tail=['tool','reply'])
        second = dict(snapshots[-1], keep=2, tail=['prompt'])
        result = index(records+encode(snapshots[:-1]+[first,second]),windows_psmux=True)
        self.assertIn('stop',result['prefixes'])
        wire = RequestHistory()
        for n in range(2100):
            wire.apply({'type':'api-request-blob','sessionId':'s','hash':str(n),'message':{'role':'assistant','content':'x'*3000}})
        self.assertLessEqual(len(wire.blobs),2048)
        self.assertLessEqual(wire.bytes,4*1024*1024)

    def test_windows_completion_metadata_with_missing_parent_keeps_history(self):
        raw = [line('question', None, message={'content': 'What is San Diego like in spring?'}),
               line('answer', 'question', type='assistant'),
               line('stop', 'unpersisted-final-response', type='system', subtype='stop_hook_summary'),
               line('end', 'stop', type='system', subtype='turn_duration')]
        repaired = index(raw, windows_psmux=True)
        self.assertEqual(set(repaired['known']), {'question', 'answer', 'stop', 'end'})
        self.assertFalse(repaired['prefixes'], 'do not invent the unpersisted final answer')
        self.assertNotEqual(repaired['signature'], index(raw)['signature'], 'rebuild the old empty cache')
        self.assertEqual(set(index(raw)['known']), {'stop', 'end'})
        direct = raw[:2] + [line('end', 'unpersisted-final-response', type='system', subtype='turn_duration')]
        self.assertEqual(set(index(direct, windows_psmux=True)['known']), {'question', 'answer', 'end'})
        for end in [line('end', None, type='system', subtype='turn_duration'),
                    line('end', 'missing', type='system', subtype='unrelated')]:
            self.assertEqual(set(index(raw[:2] + [end], windows_psmux=True)['known']), {'end'})
        # Known parents are authoritative, including a rewind's older ancestor.
        rewound = raw + [line('replacement', 'question', type='assistant'),
                         line('stop2', 'missing-again', type='system', subtype='stop_hook_summary')]
        self.assertEqual(set(index(rewound, windows_psmux=True)['known']), {'question', 'replacement', 'stop2'})
        forward = raw[:2] + [line('stop', 'late-response', type='system', subtype='stop_hook_summary'),
                            line('late-response', None, type='assistant'), line('end', 'stop', type='system', subtype='turn_duration')]
        self.assertEqual(set(index(forward, windows_psmux=True)['known']), {'late-response', 'stop', 'end'})

    def test_repeated_windows_records_preserve_the_first_missing_parent_bridge(self):
        raw = [line('question', None, message={'content': 'Suggest a walk in San Diego.'}),
               line('first', 'question', type='assistant'),
               line('next', 'missing-input', type='assistant')]
        first = index(raw, windows_psmux=True)
        repeated = index(raw + [raw[-1], raw[-1]], windows_psmux=True)
        self.assertEqual(set(first['known']), set(repeated['known']))
        self.assertEqual(first['signature'], repeated['signature'])
        raw += [raw[-1], line('stop', 'missing-final', type='system', subtype='stop_hook_summary')]
        self.assertEqual(set(index(raw + [raw[-1]], windows_psmux=True)['known']), {'question', 'first', 'next', 'stop'})

    def test_windows_resume_gap_retains_verified_history_without_inventing_input(self):
        raw = [line('morning', None, message={'content': 'A quiet San Diego morning?'}),
               line('reply', 'morning', type='assistant'),
               line('duration', 'reply', type='system', subtype='turn_duration'),
               line('resumed-thinking', 'unpersisted-prompt', type='assistant'),
               line('resumed-reply', 'resumed-thinking', type='assistant')]
        result = index(raw, windows_psmux=True)
        self.assertEqual(set(result['known']), {'morning', 'reply', 'duration', 'resumed-thinking', 'resumed-reply'})
        self.assertFalse(result['prefixes'], 'missing user text is not guessed')
        self.assertTrue(result['repair_pending'])
        self.assertEqual(set(index(raw)['known']), {'resumed-thinking', 'resumed-reply'})
        # A later explicit root or known rewind parent still excludes abandoned turns.
        self.assertEqual(set(index(raw + [line('new', None)], windows_psmux=True)['known']), {'new'})
        self.assertEqual(set(index(raw + [line('rewound', 'reply')], windows_psmux=True)['known']), {'morning', 'reply', 'rewound'})
        self.assertEqual(set(index(raw, 'morning', sum(map(len, raw)), True)['known']), set())

    def test_forward_parent_is_resolved_without_bridging_and_reconnect_signature_is_stable(self):
        prefix = [line('old', None), line('old-answer', 'old', type='assistant')]
        raw = prefix + [line('answer', 'late-user', type='assistant'), line('late-user', None), line('end', 'answer', type='system')]
        self.assertEqual(set(index(raw, windows_psmux=True)['known']), {'late-user', 'answer', 'end'})
        gap = prefix + [line('next', 'missing-user', type='assistant')]
        first = index(gap, windows_psmux=True)
        second = index(gap + [line('duration', 'next', type='system')], windows_psmux=True)
        self.assertEqual(first['signature'], second['signature'])
        self.assertNotEqual(first['signature'], index(gap + [line('rewind', 'old')], windows_psmux=True)['signature'])

    def test_parallel_tool_results_are_kept_including_out_of_order_completion(self):
        raw = [line('prompt', None),
               line('call-a', 'prompt', type='assistant', message={'id':'message-1','content':[{'type':'tool_use','id':'a'}]}),
               line('call-b', 'call-a', type='assistant', message={'id':'message-1','content':[{'type':'tool_use','id':'b'}]}),
               line('result-b', 'call-b', message={'content':[{'type':'tool_result','tool_use_id':'b'}]}),
               line('result-a', 'call-a', message={'content':[{'type':'tool_result','tool_use_id':'a'}]}),
               line('answer', 'result-a', type='assistant')]
        self.assertEqual(set(index(raw)['known']), {'prompt','call-a','call-b','result-a','result-b','answer'})
        self.assertEqual(set(index(raw + [line('replacement','prompt')])['known']), {'prompt','replacement'})

    def test_windows_missing_pasted_prompt_is_restored_before_its_linked_response(self):
        raw = [line('answer', 'missing-user', type='assistant', timestamp='2026-01-01T00:00:01Z'),
               line('call', 'answer', type='assistant'),
               line('result', 'call', message={'content': [{'type': 'tool_result'}]}),
               json.dumps({'type': 'api-request-blob', 'message': {'role': 'user', 'content': [
                   {'type': 'text', 'text': '<system-reminder>private context</system-reminder>'},
                   {'type': 'text', 'text': '<pasted_content id="test">Question?\n\nAttached files:\n/tmp/example.pdf</pasted_content>'},
               ]}}).encode() + b'\n',
               json.dumps({'type': 'last-prompt', 'leafUuid': 'result', 'lastPrompt': 'Question? Attached files: /tmp/example.pdf'}).encode() + b'\n']
        repaired = index(raw, windows_psmux=True)
        self.assertEqual(list(repaired['prefixes']), ['answer'])
        self.assertEqual(repaired['prefixes']['answer']['uuid'], 'missing-user')
        self.assertEqual(repaired['prefixes']['answer']['message']['content'], 'Question?\n\nAttached files:\n/tmp/example.pdf')
        self.assertFalse(repaired['repair_pending'])
        self.assertFalse(index(raw)['prefixes'])
        raw.append(line('replacement', None, message={'content': 'New root'}))
        self.assertFalse(index(raw, windows_psmux=True)['prefixes'], 'rewound replies are not recovered')

    def test_prompt_recovery_requires_a_missing_parent_and_unambiguous_linked_turn(self):
        last = lambda leaf, text: (json.dumps({'type': 'last-prompt', 'leafUuid': leaf, 'lastPrompt': text}) + '\n').encode()
        persisted = [line('user', None, message={'content': 'Question'}), line('answer', 'user', type='assistant'), last('answer', 'Question')]
        self.assertFalse(index(persisted, windows_psmux=True)['prefixes'])
        self.assertFalse(index([line('answer', None, type='assistant'), last('answer', 'Question')], windows_psmux=True)['prefixes'])
        gap = [line('answer', 'missing', type='assistant')]
        self.assertTrue(index(gap, windows_psmux=True)['repair_pending'])
        self.assertFalse(index(gap + [last('unknown-leaf', 'Question')], windows_psmux=True)['prefixes'])
        self.assertFalse(index(gap + [last('answer', 'First'), last('answer', 'Different')], windows_psmux=True)['prefixes'])
        self.assertEqual(index(gap + [last('answer', 'Question')], windows_psmux=True)['prefixes']['answer']['message']['content'], 'Question')

    def test_native_history_recovers_only_the_exact_snapshot_and_session(self):
        session = 'test-session'
        cwd = r'C:\work\SanDiego'
        snapshot = {'type': 'file-history-snapshot', 'messageId': 'native-input',
                    'snapshot': {'timestamp': '2026-01-01T00:00:10.123Z'}}
        history = {'sessionId': session, 'project': cwd, 'timestamp': 1767225610100,
                   'display': 'Explain the background, problem and method of this San Diego study.'}
        raw = [line('old', None, timestamp='2026-01-01T00:00:00Z'),
               json.dumps(snapshot).encode() + b'\n',
               line('answer', 'missing-runtime-parent', type='assistant', sessionId=session, cwd=cwd,
                    timestamp='2026-01-01T00:00:17Z')]
        get = lambda rows=raw, receipts=None: index(rows, windows_psmux=True, history=[history] if receipts is None else receipts)
        recovered = get()['prefixes']['answer']
        self.assertEqual(recovered['uuid'], 'native-input')
        self.assertEqual(recovered['message']['content'], history['display'])
        self.assertFalse(get()['repair_pending'])
        self.assertEqual(get(receipts=[history, history])['prefixes'], get()['prefixes'])
        for changed in [dict(history, sessionId='other'), dict(history, project=r'C:\other'),
                        dict(history, timestamp=1767225615000), dict(history, display='/clear'),
                        dict(history, display='[Pasted text #1 +5 lines]')]:
            self.assertFalse(get(receipts=[changed])['prefixes'])
        self.assertFalse(get(receipts=[history, dict(history, display='Different input')])['prefixes'])
        self.assertFalse(get(rows=[raw[0],raw[2]])['prefixes'], 'input history alone is not a turn link')
        self.assertFalse(index(raw, history=[history])['prefixes'], 'other platforms unchanged')
        self.assertFalse(get(rows=raw+[line('rewound', 'old')])['prefixes'], 'do not restore abandoned turns')
        persisted = raw[:2]+[line('native-input', 'old', message={'content': history['display']})]+raw[2:]
        self.assertFalse(get(rows=persisted)['prefixes'], 'never duplicate an existing user row')
        continuation = raw[:2]+[line('result', 'old', type='user', timestamp='2026-01-01T00:00:12Z',
                                    message={'content':[{'type':'tool_result'}]})]+raw[2:]
        self.assertFalse(get(rows=continuation)['prefixes'], 'a later tool gap is not a new input')

    def test_windows_tool_continuation_with_unpersisted_attachment_keeps_prompt(self):
        raw = [line('prompt', None, message={'content': 'Explain machine learning'}),
               line('call', 'prompt', type='assistant'),
               line('result', 'call', message={'content': [{'type': 'tool_result'}]}),
               line('attachment', 'result', type='attachment'),
               line('answer', 'missing-runtime-attachment', type='assistant')]
        self.assertEqual(set(index(raw)['known']), {'answer'}, 'macOS/Linux behavior unchanged')
        self.assertEqual(set(index(raw, windows_psmux=True)['known']), {'prompt', 'call', 'result', 'attachment', 'answer'})
        raw.append(line('replacement', 'prompt', message={'content': 'Another example'}))
        self.assertEqual(set(index(raw, windows_psmux=True)['known']), {'prompt', 'replacement'})
        self.assertEqual(set(index(raw, 'prompt', sum(map(len, raw)), True)['known']), set())

    def test_windows_does_not_bridge_human_turns_roots_or_known_rewind_parents(self):
        prefix = [line('a', None), line('b', 'a', type='assistant'),
                  line('tool', 'b', message={'content': [{'type': 'tool_result'}]})]
        for last in [line('c', 'missing'), line('c', None, type='assistant')]:
            self.assertEqual(set(index(prefix + [last], windows_psmux=True)['known']), {'c'})
        self.assertEqual(set(index(prefix + [line('c', 'a', type='assistant')], windows_psmux=True)['known']), {'a', 'c'})

    def test_rewind_retains_ancestors_and_removes_abandoned_turns(self):
        raw = [line('a', None), line('b', 'a', type='assistant'), line('c', 'b'), line('d', 'c', type='assistant'), line('e', 'b')]
        result = index(raw)
        self.assertEqual(set(result['known']), {'a', 'b', 'e'})
        self.assertEqual(set(result['discarded']), {'c', 'd'})
        self.assertEqual(result['size'], sum(map(len, raw)))

    def test_multiple_rewinds_and_sidechains(self):
        raw = [line('a', None), line('b', 'a'), line('c', 'a'), line('side', 'a', isSidechain=True), line('d', 'c'), line('e', 'a')]
        self.assertEqual(set(index(raw)['known']), {'a', 'e'})
        self.assertEqual(set(index(raw)['discarded']), {'b', 'c', 'd'})

    def test_compaction_keeps_the_earlier_history(self):
        raw = [line('a', None), line('b', None, type='system', subtype='compact_boundary'), line('c', 'b')]
        self.assertFalse(index(raw)['discarded'])

    def test_compaction_uses_the_preserved_branch_when_the_logical_attachment_is_missing(self):
        raw = [line('a', None), line('b', 'a', type='assistant'),
               line('discarded-question', 'b'), line('discarded-answer', 'discarded-question', type='assistant'),
               line('compact', None, type='system', subtype='compact_boundary',
                    logicalParentUuid='runtime-attachment',
                    compactMetadata={'preservedSegment': {'tailUuid': 'b'},
                                     'preservedMessages': {'allUuids': ['b', 'runtime-attachment']}}),
               line('summary', 'compact', isCompactSummary=True),
               line('b', 'summary', type='assistant'),
               line('after', 'b')]
        self.assertEqual(set(index(raw)['known']), {'a', 'b', 'after'})
        # With the compact summary as the latest context, history still follows
        # the preserved original chain, never the abandoned physical file tail.
        self.assertEqual(set(index(raw[:-2])['known']), {'a', 'b', 'compact', 'summary'})

    def test_compaction_prefers_a_known_logical_parent_and_supports_legacy_missing_attachments(self):
        prefix = [line('a', None), line('b', 'a'), line('c', 'b')]
        known = line('compact', None, type='system', subtype='compact_boundary', logicalParentUuid='b')
        self.assertEqual(set(index(prefix + [known])['known']), {'a', 'b', 'compact'})
        missing = line('compact', None, type='system', subtype='compact_boundary', logicalParentUuid='runtime-only')
        self.assertFalse(index(prefix + [missing])['discarded'])

    def test_metadata_partial_lines_and_unicode_do_not_change_the_chain(self):
        raw = [line('a', None, message={'content': '你好'}), b'{"type":"custom-title","customTitle":"Coffee"}\n', b'{incomplete']
        self.assertEqual(index(raw)['known'], ['a'])

    def test_confirmed_rewind_applies_before_the_next_turn_is_written(self):
        raw = [line('a', None), line('b', 'a', type='assistant'), line('c', 'b'), line('d', 'c', type='assistant')]
        size = sum(map(len, raw))
        self.assertEqual(set(index(raw, 'c', size)['known']), {'a', 'b'})
        raw.append(b'{"type":"custom-title","customTitle":"Coffee"}\n')
        self.assertEqual(set(index(raw, 'c', size)['known']), {'a', 'b'})
        raw.append(line('e', 'b', message={'content': 'Another example'}))
        self.assertEqual(set(index(raw, 'c', size)['known']), {'a', 'b', 'e'})

    def test_rewind_to_first_prompt_can_show_an_empty_conversation(self):
        raw = [line('a', None), line('b', 'a', type='assistant')]
        self.assertEqual(index(raw, 'a', sum(map(len, raw)))['known'], [])


if __name__ == '__main__':
    unittest.main()
