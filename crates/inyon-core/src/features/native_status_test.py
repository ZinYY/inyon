import pathlib,tempfile,sqlite3,json,unittest,types
from unittest.mock import patch
ROOT=pathlib.Path(__file__).parent
native=types.ModuleType('native')
exec((ROOT/'devin_status.py').read_text().replace("if __name__ == '__main__':\n    watch()",'')+'\n'+(ROOT/'native_status.py').read_text().replace("if __name__ == '__main__':\n    native_watch()",''),native.__dict__)

class NativeTest(unittest.TestCase):
 def setUp(self):
  self.tmp=tempfile.TemporaryDirectory();self.root=pathlib.Path(self.tmp.name)
 def tearDown(self):self.tmp.cleanup()
 def codex(self):
  db=sqlite3.connect(self.root/'state_5.sqlite');db.executescript('CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,rollout_path TEXT,updated_at INTEGER,source TEXT,archived INTEGER);');db.execute('INSERT INTO threads VALUES(?,?,?,?,?,0)',('park','San Diego',str(self.root/'rollout.jsonl'),100,'vscode'));db.commit();db.close()
  (self.root/'thread-writer-locks').mkdir();(self.root/'thread-writer-locks/park.lock').touch()
  db=sqlite3.connect(self.root/'thread_history_1.sqlite');db.executescript('CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,status TEXT,completed_at INTEGER,final_agent_item_id TEXT,started_at INTEGER);CREATE TABLE thread_items(thread_id TEXT,turn_id TEXT,item_id TEXT,item_json TEXT);');db.execute('INSERT INTO thread_turns VALUES(?,?,?,?,?,?)',('park','turn1','inProgress',None,None,100));db.commit();return db
 def test_reconnected_codex_is_active_without_observing_start_and_cancel_is_not_done(self):
  db=self.codex()
  with patch.object(native,'locked',return_value=True):
   reader=native.CodexObserver(self.root);self.assertEqual(reader.read()[0]['state'],'working')
   # A new observer sees the same ongoing turn after an SSH interruption.
   self.assertEqual(native.CodexObserver(self.root).read()[0]['state'],'working')
   db.execute("UPDATE thread_turns SET status='interrupted'");db.commit()
   row=reader.read()[0];self.assertEqual(row['state'],'idle');self.assertIsNone(row['completion'])
  db.close()
 def test_codex_completion_preview_and_no_false_running_without_writer(self):
  db=self.codex()
  with patch.object(native,'locked',return_value=False):self.assertEqual(native.CodexObserver(self.root).read()[0]['state'],'unknown')
  db.execute("UPDATE thread_turns SET status='completed',final_agent_item_id='answer'");db.execute('INSERT INTO thread_items VALUES(?,?,?,?)',('park','turn1','answer',json.dumps({'text':'Visit Balboa Park.'})));db.commit()
  row=native.CodexObserver(self.root).read()[0];self.assertEqual((row['completion'],row['body']),('turn1','Visit Balboa Park.'));db.close()
 def test_codex_source_is_reported_without_filtering_the_collectors_raw_rows(self):
  db=self.codex();db.close()
  for source in ['vscode','cli','exec']:
   state=sqlite3.connect(self.root/'state_5.sqlite');state.execute('UPDATE threads SET source=?',(source,));state.commit();state.close()
   with patch.object(native,'locked',return_value=True):
    rows=native.CodexObserver(self.root).read();self.assertEqual(len(rows),1);self.assertEqual(rows[0]['source'],source);self.assertEqual(rows[0]['state'],'working')
 def test_agy_background_is_active_and_completed_reply_has_stable_identity(self):
  db=sqlite3.connect(self.root/'conversation_summaries.db');db.executescript('CREATE TABLE conversation_summaries(conversation_id TEXT,title TEXT,preview TEXT,status TEXT,not_fully_idle INTEGER,killed INTEGER,last_modified_time TEXT,parent_conversation_id TEXT);');db.execute('INSERT INTO conversation_summaries VALUES(?,?,?,?,?,?,?,?)',('park','San Diego','Preview','CASCADE_RUN_STATUS_IDLE',1,0,'2026-12-13T01:00:00Z',''));db.commit()
  p=self.root/'brain/park/.system_generated/logs/transcript_full.jsonl';p.parent.mkdir(parents=True);p.write_text(json.dumps(dict(type='PLANNER_RESPONSE',status='DONE',step_index=5,created_at='2026-12-13T01:00:00Z',content='Balboa Park is ready.'))+'\n')
  with patch.object(native,'locked',return_value=True):
   reader=native.AgyObserver(self.root);row=reader.read()[0];self.assertEqual(row['state'],'working');self.assertIsNone(row['completion'])
   db.execute('UPDATE conversation_summaries SET not_fully_idle=0');db.commit();row=reader.read()[0];self.assertEqual(row['state'],'idle');self.assertEqual(row['body'],'Balboa Park is ready.');self.assertTrue(row['completion'].startswith('5:'))
   with p.open('a') as f:f.write(json.dumps(dict(type='SYSTEM_MESSAGE',content='[Message] timestamp=2026-12-13T01:00:01Z sender=park/task-2 priority=HIGH content=San Diego reminder'))+'\n')
   waking=reader.read()[0];self.assertEqual(waking['state'],'working');self.assertIsNone(waking['completion'])
   db.execute('UPDATE conversation_summaries SET killed=1');db.commit();self.assertIsNone(reader.read()[0]['completion'])
  db.close()
 def test_partial_append_and_rotation_do_not_mix_old_turns(self):
  p=self.root/'tail';p.write_text('{"type":"one"}\n{"type":');reader=native.Tail();self.assertEqual(reader.read(p),[{'type':'one'}])
  with p.open('a') as f:f.write('"two"}\n')
  self.assertEqual(reader.read(p),[{'type':'one'},{'type':'two'}])
  p.unlink();p.write_text('{"type":"new"}\n');self.assertEqual(reader.read(p),[{'type':'new'}])
 def test_readonly_does_not_allow_agent_mutation(self):
  db=self.codex();db.close();ro=native.readonly(self.root/'state_5.sqlite')
  with self.assertRaises(sqlite3.OperationalError):ro.execute('DELETE FROM threads')
  ro.close()

if __name__=='__main__':unittest.main()
