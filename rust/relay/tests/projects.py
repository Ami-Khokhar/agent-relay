#!/usr/bin/env python3
"""Nested project identities, owner-scoped lookup and restart round-trips (#1005)."""
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class ProjectsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(os.path.realpath(self.tmp.name), 'a', 'token-a')
        self.addCleanup(self.a.stop)
        self.db = self.a.state / 'teams.sqlite3'

    def test_nested_projects_round_trip_flat_data_and_cycles(self):
        state = self.a.state
        with sqlite3.connect(state / 'events.sqlite3') as db:
            db.execute("INSERT INTO events(id,origin,stream,stream_seq,kind,project_id,payload,created_at) "
                       "VALUES('legacy-evt','local','legacy-stream',1,'custom.note','flat-event','{}','2026-01-01T00:00:00Z')")
        with sqlite3.connect(state / 'peers.sqlite3') as db:
            db.execute("INSERT INTO peers(device_id,url,secret,permissions,projects,confirmed,remote_confirmed,paired_at) "
                       "VALUES('legacy-peer','http://127.0.0.1:1','x','[]','[\"flat-peer\"]',0,0,1)")
        status, listed = self.a.request('GET', '/v1/projects')
        self.assertEqual(status, 200, listed)
        self.assertEqual([(p['id'], p['name'], p['parentId'], p['path'], p['legacy']) for p in listed['projects']],
                         [('flat-event', 'flat-event', None, 'flat-event', True),
                          ('flat-peer', 'flat-peer', None, 'flat-peer', True)])

        status, empty = self.a.request('POST', '/v1/projects', {'name': 'Empty project'})
        self.assertEqual(status, 201, empty)
        empty = empty['project']
        self.assertEqual((empty['parentId'], empty['path'], empty['pathIds'], empty['legacy']),
                         (None, 'Empty project', [empty['id']], False))

        status, child = self.a.request('POST', '/v1/projects', {'name': 'Auth', 'parentId': 'flat-event'})
        self.assertEqual(status, 201, child)
        child = child['project']
        self.assertEqual((child['path'], child['pathIds']), ('flat-event / Auth', ['flat-event', child['id']]))
        status, twin = self.a.request('POST', '/v1/projects', {'name': 'Auth', 'parentId': 'flat-event'})
        self.assertEqual(status, 201, twin)
        twin = twin['project']
        self.assertEqual((twin['path'], twin['id'] != child['id']), (child['path'], True))
        status, grandchild = self.a.request('POST', '/v1/projects', {'name': 'Session', 'parentId': child['id']})
        self.assertEqual(status, 201, grandchild)
        grandchild = grandchild['project']
        self.assertEqual((grandchild['path'], grandchild['pathIds']),
                         ('flat-event / Auth / Session', ['flat-event', child['id'], grandchild['id']]))
        status, under_flat = self.a.request('POST', '/v1/projects', {
            'id': 'flat-child', 'name': 'Under legacy', 'parentId': 'flat-peer'})
        self.assertEqual(status, 201, under_flat)
        self.assertEqual((under_flat['project']['path'], under_flat['project']['id']),
                         ('flat-peer / Under legacy', 'flat-child'))
        status, shadow = self.a.request('POST', '/v1/projects', {'id': 'flat-event', 'name': 'Shadow'})
        self.assertEqual((status, shadow.get('error')), (409, 'project_exists'))
        status, fetched = self.a.request('GET', '/v1/projects/' + child['id'])
        self.assertEqual((status, fetched.get('project')), (200, child))

        for moving, parent in ((child['id'], grandchild['id']), (child['id'], child['id'])):
            status, refused = self.a.request('PATCH', '/v1/projects/' + moving, {'parentId': parent})
            self.assertEqual((status, refused.get('error')), (409, 'project_cycle'))
        status, unchanged = self.a.request('GET', '/v1/projects/' + child['id'])
        self.assertEqual((status, unchanged['project']['parentId']), (200, 'flat-event'))

        with sqlite3.connect(self.db) as db:
            db.execute("INSERT INTO projects(id,owner,name,parent_id,created,updated) "
                       "VALUES('foreign','other-owner','Foreign',NULL,1,1)")
        status, refused = self.a.request('PATCH', '/v1/projects/' + child['id'], {'parentId': 'foreign'})
        self.assertEqual((status, refused.get('error')), (403, 'forbidden_parent'))
        self.assertEqual(self.a.request('GET', '/v1/projects/foreign')[0], 404)
        listed = self.a.request('GET', '/v1/projects')[1]
        self.assertNotIn('foreign', [p['id'] for p in listed['projects']])

        status, team = self.a.request('POST', '/v1/teams', {
            'objective': 'Synthetic project team',
            'participants': [{'id': 'worker', 'agentId': 'echo'}]})
        self.assertEqual(status, 201, team)
        status, credential = self.a.request('POST', '/v1/teams/%s/credentials' % team['team']['id'],
                                            {'participantId': 'worker'})
        self.assertEqual(status, 201, credential)
        status, denied = self.a.request('GET', '/v1/projects/' + grandchild['id'], token=credential['token'])
        self.assertEqual(status, 403, denied)

        before = self.a.request('GET', '/v1/projects')[1]['projects']
        self.a.stop()
        self.a.start()
        status, after = self.a.request('GET', '/v1/projects')
        self.assertEqual(status, 200, after)
        self.assertEqual(after['projects'], before)

    def test_validation_and_owner_boundary(self):
        for method, path, body, expected in (
            ('POST', '/v1/projects', {}, 400),
            ('POST', '/v1/projects', {'name': '   '}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'parentId': ''}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'extra': True}, 400),
            ('POST', '/v1/projects', {'name': 'Ok', 'parentId': 'missing'}, 404),
            ('PATCH', '/v1/projects/missing', {'name': 'Nope'}, 404),
        ):
            self.assertEqual(self.a.request(method, path, body)[0], expected, (method, path, body))
        status, created = self.a.request('POST', '/v1/projects', {'name': 'Flat'})
        self.assertEqual(status, 201, created)
        project_id = created['project']['id']
        self.assertEqual(self.a.request('PUT', '/v1/projects/' + project_id, {'name': 'No'})[0], 405)
        self.assertEqual(self.a.request('DELETE', '/v1/projects/' + project_id)[0], 405)
        self.assertEqual(self.a.request('PATCH', '/v1/projects/' + project_id, {})[0], 400)
        status, renamed = self.a.request('PATCH', '/v1/projects/' + project_id, {'name': 'Renamed', 'parentId': None})
        self.assertEqual(status, 200, renamed)
        self.assertEqual((renamed['project']['name'], renamed['project']['path']), ('Renamed', 'Renamed'))
        self.assertEqual(self.a.request('GET', '/v1/projects', token='wrong-token')[0], 403)
        self.assertEqual(self.a.request('GET', '/v1/projects', token=False)[0], 401)
        self.assertEqual(os.stat(self.db).st_mode & 0o777, 0o600)


if __name__ == '__main__':
    unittest.main()
