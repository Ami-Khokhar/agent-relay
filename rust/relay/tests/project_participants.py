#!/usr/bin/env python3
"""Project participants, links, deliveries, removal and restart (#1009)."""
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from peers import Peer


class ProjectParticipantsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.a = Peer(os.path.realpath(self.tmp.name), 'a', 'token-a')
        self.addCleanup(self.a.stop)

    def req(self, method, path, body=None, token='token-a'):
        return self.a.request(method, path, body, token=token)

    def project(self, name, parent=None):
        payload = {'name': name}
        if parent:
            payload['parentId'] = parent
        status, body = self.req('POST', '/v1/projects', payload)
        self.assertEqual(status, 201, body)
        return body['project']

    def add(self, project, participant):
        status, body = self.req('POST', '/v1/projects/%s/participants' % project,
                                {'participantId': participant, 'kind': 'agent'})
        self.assertEqual(status, 201, body)
        self.assertEqual(body['participantId'], participant)
        return body['token']

    def inbox(self, project, token):
        status, body = self.req('GET', '/v1/projects/%s/inbox' % project, token=token)
        return status, body

    def test_empty_solo_peers_team_solo_and_restart(self):
        root = self.project('Root')
        branch_a = self.project('Branch', root['id'])
        branch_b = self.project('Branch', root['id'])
        self.assertNotEqual(branch_a['id'], branch_b['id'])
        self.assertEqual(branch_a['path'], branch_b['path'])

        # empty
        self.assertEqual(self.req('GET', '/v1/projects/%s/participants' % root['id'])[1], {'participants': []})
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token='bogus')[0], 403)
        status, empty_send = self.req('POST', '/v1/projects/%s/deliveries' % root['id'], {'body': 'hello'})
        self.assertEqual((status, empty_send.get('error')), (409, 'no_participants'))

        # solo, and a member of a child gets no implicit access to parent or sibling
        solo = self.add(root['id'], 'solo')
        listed = self.req('GET', '/v1/projects/%s/participants' % root['id'])[1]['participants']
        self.assertEqual([(p['participantId'], p['kind']) for p in listed], [('solo', 'agent')])
        status, got = self.req('GET', '/v1/projects/' + root['id'], token=solo)
        self.assertEqual((status, got['project']['id']), (200, root['id']))
        status, mine = self.req('GET', '/v1/projects', token=solo)
        self.assertEqual((status, [p['id'] for p in mine['projects']]), (200, [root['id']]))
        status, sent = self.req('POST', '/v1/projects/%s/deliveries' % root['id'], {'body': ' solo note '})
        self.assertEqual((status, sent['deliveredTo']), (201, ['solo']))
        status, box = self.inbox(root['id'], solo)
        self.assertEqual(status, 200, box)
        self.assertEqual([(d['id'], d['body']) for d in box['deliveries']], [(sent['deliveryIds'][0], 'solo note')])

        child_token = self.add(branch_a['id'], 'solo')
        self.assertEqual(self.req('GET', '/v1/projects/' + branch_a['id'], token=child_token)[0], 200)
        for denied in (branch_b['id'], root['id']):
            self.assertEqual(self.req('GET', '/v1/projects/' + denied, token=child_token)[0], 403)
        self.assertEqual([p['id'] for p in self.req('GET', '/v1/projects', token=child_token)[1]['projects']],
                         [branch_a['id']])

        # removing membership blocks project reads and deliveries; re-adding rotates the credential
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/solo' % root['id'])[0], 200)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=solo)[0], 403)
        self.assertEqual(self.inbox(root['id'], solo)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects', token=solo)[0], 403)
        status, empty_send = self.req('POST', '/v1/projects/%s/deliveries' % root['id'], {'body': 'again'})
        self.assertEqual((status, empty_send.get('error')), (409, 'no_participants'))
        solo2 = self.add(root['id'], 'solo')
        self.assertNotEqual(solo, solo2)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=solo)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=solo2)[0], 200)
        self.assertEqual(len(self.req('GET', '/v1/projects/%s/participants' % root['id'])[1]['participants']), 1)

        # peers: addressed deliveries are visible only to their recipient
        peer_a = self.add(root['id'], 'peer-a')
        peer_b = self.add(root['id'], 'peer-b')
        for token in (peer_a, peer_b):
            self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=token)[0], 200)
        status, addressed = self.req('POST', '/v1/projects/%s/deliveries' % root['id'],
                                     {'recipientId': 'peer-b', 'body': 'for peer b'})
        self.assertEqual((status, addressed['deliveredTo']), (201, ['peer-b']))
        self.assertEqual([d['body'] for d in self.inbox(root['id'], peer_b)[1]['deliveries']], ['for peer b'])
        self.assertEqual(self.inbox(root['id'], peer_a)[1]['deliveries'], [])
        self.assertEqual(self.req('POST', '/v1/projects/%s/deliveries' % root['id'],
                                  {'recipientId': 'ghost', 'body': 'x'})[0], 404)

        # team and session links are references only; no access or team rules are inherited
        status, team = self.req('POST', '/v1/teams', {
            'objective': 'Synthetic linked team',
            'participants': [{'id': 'worker', 'agentId': 'echo'}, {'id': 'peer', 'agentId': 'echo'}]})
        self.assertEqual(status, 201, team)
        run_id = team['team']['id']
        status, team_token = self.req('POST', '/v1/teams/%s/credentials' % run_id, {'participantId': 'worker'})
        self.assertEqual(status, 201, team_token)
        status, linked = self.req('POST', '/v1/projects/%s/links' % root['id'], {'kind': 'team', 'refId': run_id})
        self.assertEqual(status, 201, linked)
        self.assertEqual(self.req('POST', '/v1/projects/%s/links' % root['id'], {'kind': 'team', 'refId': run_id})[0], 200)
        status, session = self.req('POST', '/v1/sessions', {'name': 'Synthetic linked session'})
        self.assertEqual(status, 201, session)
        sid = session['sessionId']
        self.assertEqual(self.req('POST', '/v1/projects/%s/links' % root['id'],
                                  {'kind': 'session', 'refId': sid})[0], 201)
        links = self.req('GET', '/v1/projects/%s/links' % root['id'])[1]['links']
        self.assertEqual([(l['kind'], l['refId']) for l in links], [('session', sid), ('team', run_id)])
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=team_token['token'])[0], 403)
        self.assertEqual(self.req('GET', '/v1/teams/' + run_id, token=peer_a)[0], 403)
        team_before = self.req('GET', '/v1/teams/' + run_id)[1]['team']
        status, posted = self.req('POST', '/v1/teams/%s/messages' % run_id,
                                  {'recipientId': 'worker', 'body': 'thread note'})
        self.assertEqual(status, 200, posted)
        team_after_message = self.req('GET', '/v1/teams/' + run_id)[1]['team']
        event_ids = [(e['id'], e['thread_id'], e['actor']) for e in team_after_message['events']]
        self.assertTrue(set((e['id'], e['thread_id'], e['actor']) for e in team_before['events']) <= set(event_ids))

        # team -> solo: remove peers, keep explicit history ids and separately authorized team access
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/peer-b' % root['id'])[0], 200)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=peer_b)[0], 403)
        self.assertEqual(self.inbox(root['id'], peer_b)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=peer_a)[0], 200)
        status, rest = self.req('POST', '/v1/projects/%s/deliveries' % root['id'], {'body': 'solo audience'})
        self.assertEqual((status, rest['deliveredTo']), (201, ['peer-a', 'solo']))
        self.assertEqual(self.inbox(root['id'], peer_a)[1]['deliveries'][-1]['body'], 'solo audience')
        team_after_remove = self.req('GET', '/v1/teams/' + run_id)[1]['team']
        self.assertEqual([(e['id'], e['thread_id'], e['actor']) for e in team_after_remove['events']], event_ids)
        self.assertEqual(self.req('GET', '/v1/teams/%s/inbox' % run_id, token=team_token['token'])[0], 200)

        # restart keeps membership, credentials, deliveries and links; removed token stays denied
        before_inbox = self.inbox(root['id'], peer_a)[1]
        self.a.stop()
        self.a.start()
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=peer_a)[0], 200)
        self.assertEqual(self.inbox(root['id'], peer_a)[1], before_inbox)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=peer_b)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects/' + root['id'], token=solo)[0], 403)
        self.assertEqual(len(self.req('GET', '/v1/projects/%s/links' % root['id'])[1]['links']), 2)
        self.assertEqual([p['participantId'] for p in self.req('GET', '/v1/projects/%s/participants' % root['id'])[1]['participants']],
                         ['solo', 'peer-a'])

        self.assertEqual(self.req('DELETE', '/v1/projects/%s/links/team/%s' % (root['id'], run_id))[0], 200)
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/links/team/%s' % (root['id'], run_id))[0], 404)
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/links/session/%s' % (root['id'], sid))[0], 200)
        self.assertEqual(self.req('GET', '/v1/projects/%s/links' % root['id'])[1]['links'], [])
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/peer-a' % root['id'])[0], 200)
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/solo' % root['id'])[0], 200)
        self.assertEqual(self.req('GET', '/v1/projects/%s/participants' % root['id'])[1]['participants'], [])

    def test_validation_and_boundaries(self):
        project = self.project('Validation')
        pid = project['id']
        other = self.project('Other')
        for body in ({}, {'participantId': 'owner'}, {'participantId': ''}, {'participantId': '../x'},
                     {'participantId': 'worker', 'kind': 'human'}, {'participantId': 'worker', 'extra': 1}):
            self.assertEqual(self.req('POST', '/v1/projects/%s/participants' % pid, body)[0], 400, body)
        self.assertEqual(self.req('POST', '/v1/projects/missing/participants', {'participantId': 'worker'})[0], 404)
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/ghost' % pid)[0], 404)
        token = self.add(pid, 'worker')
        for path, body, expected in (
            ('links', {'kind': 'team', 'refId': 'missing'}, 404),
            ('links', {'kind': 'session', 'refId': 'missing'}, 404),
            ('links', {'kind': 'other', 'refId': 'x'}, 400),
            ('links', {'kind': 'team', 'refId': 'x', 'extra': 1}, 400),
            ('deliveries', {'body': ''}, 400),
            ('deliveries', {'recipientId': 'ghost', 'body': 'hi'}, 404),
        ):
            self.assertEqual(self.req('POST', '/v1/projects/%s/%s' % (pid, path), body)[0], expected, (path, body))
        self.assertEqual(self.req('GET', '/v1/projects/%s/participants' % pid, token=token)[0], 403)
        self.assertEqual(self.req('DELETE', '/v1/projects/%s/participants/worker' % pid, token=token)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects/' + other['id'], token=token)[0], 403)
        rotated = self.add(pid, 'worker')
        self.assertNotEqual(token, rotated)
        self.assertEqual(self.req('GET', '/v1/projects/' + pid, token=token)[0], 403)
        self.assertEqual(self.req('GET', '/v1/projects/' + pid, token=rotated)[0], 200)
        self.assertEqual(self.req('GET', '/v1/projects/' + pid)[0], 200)


if __name__ == '__main__':
    unittest.main()
