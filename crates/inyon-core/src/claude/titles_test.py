import json
from pathlib import Path
import tempfile
import unittest
from titles import project, read, LIMIT


def lines(*rows):
    return b''.join(json.dumps(r, ensure_ascii=False).encode() + b'\n' for r in rows)


class ProjectionTests(unittest.TestCase):
    def test_only_names_lineage_and_first_human_prompt_cross_wire(self):
        data = lines(
            {'type': 'custom-title', 'customTitle': 'Old park', 'sessionId': 'new'},
            {'type': 'derived-from', 'sessions': [{'type': 'claude_code_session', 'id': 'old', 'via': 'clear'}]},
            {'type': 'api-request-blob', 'secret': 'never transfer'},
            {'type': 'user', 'isMeta': True, 'message': {'content': 'not a prompt'}},
            {'type': 'user', 'message': {'content': [{'type': 'tool_result', 'content': 'private tool result'}]}},
            {'type': 'user', 'message': {'content': '<command-name>/clear</command-name>'}},
            {'type': 'user', 'message': {'content': '<pasted_content>San Diego beaches?\nAttached files:\n/private/file</pasted_content>'}},
            {'type': 'user', 'message': {'content': 'second prompt'}},
        )
        result = list(project(data))
        self.assertEqual([r['type'] for r in result], ['custom-title', 'derived-from', 'user'])
        self.assertEqual(result[-1]['message']['content'], '<pasted_content>San Diego beaches?')
        self.assertNotIn('secret', json.dumps(result))
        self.assertNotIn('/private', json.dumps(result))

    def test_bounded_prefix_keeps_first_prompt_and_tail_rename(self):
        initial = lines({'type': 'custom-title', 'customTitle': 'Old park'},
                        {'type': 'derived-from', 'sessions': [{'type': 'claude_code_session', 'via': 'clear'}]},
                        {'type': 'user', 'message': {'content': 'San Diego weather?'}})
        late = lines({'type': 'user', 'message': {'content': '<command-name>/rename</command-name><command-args>Weekend walk</command-args>'}},
                     {'type': 'custom-title', 'customTitle': 'Weekend walk'})
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / 'chat.jsonl'
            path.write_bytes(initial + lines({'type': 'diagnostic', 'data': 'x' * (LIMIT * 3)}) + late)
            full = list(read(path))
            self.assertEqual(full[2]['message']['content'], 'San Diego weather?')
            self.assertEqual(full[-1]['customTitle'], 'Weekend walk')
            self.assertEqual(len(full), 5)
            self.assertEqual(list(read(path, len(initial))), list(project(initial)))
            self.assertLess(len(json.dumps(full)), 1000)

    def test_foreign_record_does_not_consume_the_first_prompt(self):
        rows = lines(
            {'type': 'user', 'sessionId': 'old', 'message': {'content': 'Old topic'}},
            {'type': 'user', 'sessionId': 'new', 'message': {'content': 'San Diego coastline'}},
            {'type': 'custom-title', 'sessionId': 'old', 'customTitle': 'Old title'},
        )
        result = list(project(rows, session='new'))
        self.assertEqual([r['message']['content'] for r in result], ['San Diego coastline'])

    def test_partial_json_and_sidechains_never_supply_a_title(self):
        self.assertEqual(list(project(b'{"type":"custom-title","customTitle":"partial')), [])
        self.assertEqual(list(project(lines({'type': 'custom-title', 'customTitle': 'child', 'isSidechain': True}))), [])


if __name__ == '__main__':
    unittest.main()
