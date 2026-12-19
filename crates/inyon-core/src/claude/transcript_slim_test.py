import json
import unittest
from transcript_slim import slim_line


class SlimTests(unittest.TestCase):
    def test_diagnostic_payloads_are_not_transmitted(self):
        for kind in ['api-request', 'api-request-blob', 'api-request-shape', 'api-request-route', 'data-flow-records', 'atis-latch', 'session-owner', 'file-history-snapshot']:
            raw = (json.dumps({'type': kind, 'payload': 'X' * 100000}) + '\n').encode()
            self.assertEqual(slim_line(raw), b'{"type":"api-request"}\n' if kind == 'api-request' else b'{}\n')

    def test_user_text_and_nested_type_names_are_preserved(self):
        raw = (json.dumps({'type': 'user', 'message': {'content': 'San Diego\n' * 100000}, 'nested': {'type': 'api-request'}}) + '\n').encode()
        self.assertEqual(slim_line(raw), raw)
        partial = b'part of a JSON line "type":"api-request"}\n'
        self.assertEqual(slim_line(partial), partial)

    def test_images_with_json_whitespace_are_slimmed_without_dropping_text(self):
        row = {'type': 'user', 'message': {'content': [{'type': 'text', 'text': 'San Diego'}, {'type': 'image', 'source': {'type': 'base64', 'data': 'A' * 100000}}]}}
        slim = json.loads(slim_line((json.dumps(row) + '\n').encode()))
        self.assertEqual(slim['message']['content'][0]['text'], 'San Diego')
        self.assertEqual(slim['message']['content'][1]['source']['data'], '…')


if __name__ == '__main__':
    unittest.main()
