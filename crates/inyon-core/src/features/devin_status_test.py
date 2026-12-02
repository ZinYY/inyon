import importlib.util, pathlib, tempfile, sqlite3, json, unittest
spec=importlib.util.spec_from_file_location('status',pathlib.Path(__file__).with_name('devin_status.py'));status=importlib.util.module_from_spec(spec);spec.loader.exec_module(status)
class StatusTest(unittest.TestCase):
 def setUp(self):
  self.tmp=tempfile.TemporaryDirectory();self.path=pathlib.Path(self.tmp.name)/'sessions.db';self.db=sqlite3.connect(self.path)
  self.db.executescript('CREATE TABLE sessions(id TEXT PRIMARY KEY,title TEXT,main_chain_id INTEGER,hidden INTEGER,last_activity_at INTEGER); CREATE TABLE message_nodes(session_id TEXT,node_id INTEGER,parent_node_id INTEGER,chat_message TEXT,UNIQUE(session_id,node_id)); INSERT INTO sessions VALUES("park","San Diego",NULL,0,1);')
 def tearDown(self):self.db.close();self.tmp.cleanup()
 def node(self,n,role,finish=None,tools=None,parent=None):
  msg=dict(message_id='message-'+str(n),role=role,content='San Diego',metadata={'is_user_input':role=='user','finish_reason':finish},tool_calls=tools)
  self.db.execute('INSERT INTO message_nodes VALUES(?,?,?,?)',('park',n,parent,json.dumps(msg)));self.db.execute('UPDATE sessions SET main_chain_id=?',(n,));self.db.commit()
 def test_completed_and_interrupted_are_distinct(self):
  self.node(1,'user');self.assertEqual(status.classify(self.db,'park',1,True)[0],'working');self.assertEqual(status.classify(self.db,'park',1,False)[0],'unknown')
  self.node(2,'assistant','stop',parent=1);self.assertEqual(status.classify(self.db,'park',2,False)[:2],('idle','message-2'))
 def test_tool_finish_is_not_turn_finish_and_system_tail_is_skipped(self):
  self.node(1,'assistant','stop',[{'id':'a'}]);self.assertEqual(status.classify(self.db,'park',1,True)[0],'working')
  self.node(2,'assistant','stop',parent=1);self.node(3,'system',parent=2);self.assertEqual(status.classify(self.db,'park',3,True)[1],'message-2')
 def test_read_only_cache_detects_in_place_finalization_and_process_exit(self):
  self.node(1,'assistant');r=status.Observer(self.path)
  self.assertEqual(r.read({'park':12},{'park':'%7'})[0]['state'],'working')
  self.assertEqual(r.read({},{} )[0]['state'],'unknown')
  self.db.execute('UPDATE message_nodes SET chat_message=?',(json.dumps({'message_id':'final','role':'assistant','content':'Done','metadata':{'finish_reason':'stop'}}),));self.db.commit()
  self.assertEqual(r.read({},{} )[0]['completion'],'final')
  with self.assertRaises(sqlite3.OperationalError):r.db.execute('DELETE FROM sessions')
  r.close()
 def test_selected_branch_only(self):
  self.node(1,'assistant','stop');self.node(2,'user');self.assertEqual(status.classify(self.db,'park',2,True)[0],'working')
 def test_native_interruption_stops_activity_without_completion_and_resume_works(self):
  self.node(1,'user')
  self.node(2,'system',parent=1)
  marker={'role':'system','content':'[Response interrupted by user]','metadata':{'telemetry':{'source':'response_interrupted','operation':'injection'}}}
  self.db.execute('UPDATE message_nodes SET chat_message=? WHERE node_id=2',(json.dumps(marker),));self.db.commit()
  for alive in (True,False):self.assertEqual(status.classify(self.db,'park',2,alive),('idle',None,None))
  self.node(3,'system',parent=2);self.assertEqual(status.classify(self.db,'park',3,True),('idle',None,None))
  self.node(4,'user',parent=3);self.assertEqual(status.classify(self.db,'park',4,True)[0],'working')
  self.node(5,'assistant','stop',parent=4);self.assertEqual(status.classify(self.db,'park',5,True)[1],'message-5')
 def test_quoted_interruption_text_is_not_native_cancellation(self):
  self.node(1,'user')
  self.db.execute('UPDATE message_nodes SET chat_message=?',(json.dumps({'role':'user','content':'[Response interrupted by user]','metadata':{'is_user_input':True,'telemetry':{'source':'response_interrupted'}}}),));self.db.commit()
  self.assertEqual(status.classify(self.db,'park',1,True)[0],'working')
 def test_cached_observer_notices_cancellation_while_shared_agent_stays_alive(self):
  self.node(1,'user');r=status.Observer(self.path)
  self.assertEqual(r.read({'park':12},{})[0]['state'],'working')
  self.node(2,'system',parent=1)
  self.db.execute('UPDATE message_nodes SET chat_message=? WHERE node_id=2',(json.dumps({'role':'system','metadata':{'telemetry':{'source':'response_interrupted'}}}),));self.db.commit()
  cancelled=r.read({'park':12},{})[0]
  self.assertEqual(cancelled['state'],'idle');self.assertIsNone(cancelled['completion']);r.close()
if __name__=='__main__':unittest.main()
