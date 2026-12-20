#!/usr/bin/env python3
"""Native admission gate honors persisted Python update transaction state."""
import hashlib, json, os, socket, subprocess, sys, tempfile, time, unittest
from pathlib import Path
import urllib.error, urllib.request

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'src'))
import update_transaction as tx
BIN = Path(os.environ.get('RELAY_NATIVE_BINARY', ROOT / 'rust/relay/target/debug/agent-relay'))

class UpdateState(unittest.TestCase):
    def test_restart_gate_credentials_corruption_and_clear(self):
        with tempfile.TemporaryDirectory() as tmp:
            home=Path(tmp); state=home/'agent-relay'; state.mkdir(mode=0o700)
            agents=home/'agents.json'; agents.write_text(json.dumps({'agents':[{'id':'echo','type':'command','command':'/bin/echo'}]}))
            with socket.socket() as sock: sock.bind(('127.0.0.1',0)); port=sock.getsockname()[1]
            env=os.environ.copy(); env.update(XDG_STATE_HOME=tmp,AGENT_RELAY_TOKEN='owner',AGENT_RELAY_PORT=str(port),AGENT_RELAY_AGENTS_FILE=str(agents),A2A_AGENTS_FILE=str(agents))
            env.pop('AGENT_RELAY_WORKER_TOKEN',None)
            def req(method,path,body=None,token='owner'):
                headers={'Content-Type':'application/json'}
                if token: headers['Authorization']='Bearer '+token
                request=urllib.request.Request('http://127.0.0.1:%d%s'%(port,path),data=None if body is None else json.dumps(body).encode(),headers=headers,method=method)
                try:
                    with urllib.request.urlopen(request,timeout=3) as r: return r.status,json.load(r)
                except urllib.error.HTTPError as e: return e.code,json.loads(e.read())
            def write_live():
                record=dict(schema=tx.TRANSACTION_SCHEMA,transactionId='txn-test',phase='prepared',revision='b'*40,binding=tx.install_fingerprint(state),state=[],evidence=[])
                tx._write_journal(state,record)
            def spawn():
                proc=subprocess.Popen([str(BIN),'serve'],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE)
                for _ in range(100):
                    if proc.poll() is not None: self.fail(proc.stderr.read().decode())
                    try: req('GET','/v1/status'); return proc
                    except (OSError,urllib.error.URLError): time.sleep(.05)
                self.fail('relay did not start')
            def stop(proc): proc.terminate(); proc.wait(timeout=5)
            write_live(); proc=spawn()
            try:
                self.assertEqual(req('POST','/v1/tasks',{'agentId':'echo','input':'blocked'})[0],503)
                self.assertEqual(req('POST','/v1/workflows',{'name':'blocked','steps':[]})[0],503)
                self.assertEqual(req('GET','/v1/admin/update/state','bad')[0],401)
                self.assertEqual(req('GET','/v1/admin/update/state')[0],200)
                self.assertEqual(req('POST','/v1/admin/update/state')[1]['admissionClosed'],True)
            finally: stop(proc)
            barrier=state/'update'/tx.BARRIER_NAME
            barrier.write_text('{'); barrier.chmod(0o600)
            proc=spawn()
            try:
                self.assertEqual(req('POST','/v1/tasks',{'agentId':'echo','input':'blocked'})[0],503)
                self.assertNotEqual(req('GET','/v1/admin/update/state')[0],200)
                self.assertNotEqual(req('POST','/v1/admin/update/state',token='wrong')[0],200)
            finally: stop(proc)
            barrier.unlink(); tx.clear_transaction('txn-test',state_dir=state)
            proc=spawn()
            try:
                self.assertEqual(req('POST','/v1/admin/update/state')[0],200)
                self.assertIn(req('POST','/v1/tasks',{'agentId':'echo','input':'open'})[0],(200,202))
            finally: stop(proc)

if __name__=='__main__': unittest.main()
