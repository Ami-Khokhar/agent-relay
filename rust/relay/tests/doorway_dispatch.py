#!/usr/bin/env python3
"""Owner CLI dispatch claims one doorway job before contacting a fake Relay."""
import json, os, subprocess, sys, tempfile, threading, time, unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import cloud_doorway as door
BINARY = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))

class DoorwayDispatch(unittest.TestCase):
    def test_claim_precedes_single_dispatch_and_refusals_are_local(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); profiles={'safe':{'agentId':'echo','cwd':tmp,'input':'fixed input'}}
            (root/'lab-profiles.json').write_text(json.dumps(profiles)); (root/'lab-profiles.json').chmod(0o600)
            db=door.connect(root/'lab.sqlite3'); token=door.issue(db,'test',['safe'],profiles)
            principal=token.split('.')[0][6:]
            def job(rid, now=100, tracked=False):
                value=door.dispatch_tool(db,principal,profiles,'submit_job',{'profile':'safe','requestId':rid},now)
                if tracked:
                    db.execute('CREATE TABLE IF NOT EXISTS poll_tracking(id TEXT PRIMARY KEY)')
                    db.execute('INSERT INTO poll_tracking VALUES(?)',(value['jobId'],))
                    db.execute('UPDATE keys SET digest=NULL WHERE id=?',(principal,))
                row=db.execute('SELECT * FROM jobs WHERE id=?',(value['jobId'],)).fetchone()
                digest=door.approval_view(row,profiles['safe'])[1]
                return value['jobId'],digest
            seen=[]; mode=['ok']
            class Handler(BaseHTTPRequestHandler):
                def log_message(self,*a): pass
                def do_POST(self):
                    body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                    row=db.execute('SELECT status FROM jobs WHERE id=?',(body['requestId'].removeprefix('doorway-'),)).fetchone()
                    seen.append((row['status'] if row else None,body))
                    if mode[0]=='lost': self.connection.shutdown(1); self.connection.close(); return
                    code=400 if mode[0]=='refuse' else 200
                    result={'error':'unknown_agent'} if code==400 else {'id':'task-1','status':'queued'}
                    data=json.dumps(result).encode(); self.send_response(code); self.send_header('Content-Length',str(len(data))); self.end_headers(); self.wfile.write(data)
            server=HTTPServer(('127.0.0.1',0),Handler); thread=threading.Thread(target=server.serve_forever,daemon=True); thread.start()
            env=dict(os.environ); env.pop('AGENT_RELAY_WORKER_TOKEN',None)
            def cli(*args): return subprocess.run([str(BINARY),'doorway','--state',str(root),'--relay-port',str(server.server_port),*args],env=env,capture_output=True,text=True,timeout=10)
            try:
                jid,digest=job('one')
                self.assertNotEqual(cli('approve',jid,'0'*64).returncode,0); self.assertFalse(seen)
                self.assertEqual(cli('approve',jid,digest).returncode,0); self.assertEqual(seen[0][0],'claimed')
                self.assertNotEqual(cli('approve',jid,digest).returncode,0); self.assertEqual(len(seen),1)
                refused,rd=job('refused'); mode[0]='refuse'; self.assertNotEqual(cli('approve',refused,rd).returncode,0)
                self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?',(refused,)).fetchone()[0],'refused')
                lost,ld=job('lost'); mode[0]='lost'; self.assertNotEqual(cli('approve',lost,ld).returncode,0)
                self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?',(lost,)).fetchone()[0],'claimed')
                self.assertNotEqual(cli('approve',lost,ld).returncode,0); self.assertEqual(len(seen),3)
                denied,dd=job('deny'); self.assertEqual(cli('deny',denied).returncode,0)
                self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?',(denied,)).fetchone()[0],'denied')
                expired,ed=job('expired'); db.execute('UPDATE jobs SET expires=0 WHERE id=?',(expired,))
                self.assertNotEqual(cli('approve',expired,ed).returncode,0)
                self.assertNotEqual(cli('deny',expired).returncode,0)
                imported,idigest=job('imported',tracked=True)
                self.assertNotEqual(cli('approve',imported,idigest).returncode,0)
                self.assertEqual(db.execute('SELECT status FROM jobs WHERE id=?',(imported,)).fetchone()[0],'pending')
            finally: db.close(); server.shutdown(); thread.join(); server.server_close()

if __name__=='__main__': unittest.main()
