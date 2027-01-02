import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

from helper import Artifactd, artifactd_binary, call

PAGE = '<h1 id="headline">Quarterly review</h1>'


class ArtifactCommands(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        self.page = self.folder / 'report.html'
        self.page.write_text(PAGE)
        self.service = Artifactd(self.folder / 'artifacts')
        self.addCleanup(self.service.stop)

    def run_command(self, *args, **env):
        return subprocess.run(
            [str(artifactd_binary()), *args], cwd=self.folder, capture_output=True, text=True, timeout=30,
            env={**os.environ, 'AGENT_ARTIFACTS_URL': self.service.base, 'AGENT_ARTIFACTS_DIR': str(self.folder / 'artifacts'), **env})

    def shown(self, *args, **env):
        done = self.run_command(*args, **env)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def answer(self, *args, **env):
        return json.loads(self.shown(*args, '--json', **env))

    def refused(self, *args):
        done = self.run_command(*args)
        self.assertNotEqual(done.returncode, 0, done.stdout)
        return done.stderr

    def publish(self, *args):
        return self.answer('publish', str(self.page), '--title', 'Quarterly review', '--as', '@writer', *args)

    def test_a_page_is_published_twice_found_and_removed(self):
        first = self.publish()
        self.assertEqual((first['slug'], first['version'], first['origin']['handle']), ('quarterly-review', 1, '@writer'))
        self.assertEqual(self.publish()['slug'], 'quarterly-review-2')
        self.assertEqual(self.publish('--slug', first['slug'], '--note', 'shorter')['version'], 2)
        self.assertEqual(sorted(item['slug'] for item in self.answer('list')['artifacts']),
                         ['quarterly-review', 'quarterly-review-2'])
        shown = self.answer('show', first['slug'])
        self.assertEqual([(version['n'], version['bytes']) for version in shown['versions']], [(1, len(PAGE)), (2, len(PAGE))])
        self.assertIn('deleted quarterly-review', self.shown('rm', first['slug']))
        self.assertIn('not_found', self.refused('show', first['slug']))
        self.assertIn('no such file', self.refused('publish', str(self.folder / 'missing.html')))

    def test_an_agent_keeps_its_session_until_it_asks_for_a_new_one_or_leaves(self):
        page = self.publish()
        slug = page['slug']
        attached = self.answer('attach', slug, '--as', '@reader', '--lease', '30')
        self.assertGreater(attached['presence']['leaseUntil'], time.time())
        again = self.answer('attach', slug, '--as', '@reader')
        self.assertEqual(again['session']['id'], attached['session']['id'])
        new = self.answer('attach', slug, '--new', AGENT_ARTIFACTS_AS='@reader', AGENT_ARTIFACTS_SESSION='s-of-the-shell')
        self.assertNotIn(new['session']['id'], ('s-of-the-shell', attached['session']['id']))
        self.assertEqual(self.answer('sessions', slug)['handles'], ['@writer', '@reader'])
        for session in (new, attached):
            left = self.answer('detach', slug, '--as', '@reader')
            self.assertEqual([item['id'] for item in left['detached']], [session['session']['id']])
        self.assertEqual([item['id'] for item in left['sessions']], [page['session']])
        self.assertIn('no session for @reader', self.refused('detach', slug, '--as', '@reader'))
        own = self.answer('attach', slug, '--as', '@writer', '--new')
        self.assertEqual(self.answer('detach', slug, '--as', '@writer')['detached'][0]['id'], own['session']['id'])
        self.assertIn('invalid handle', self.refused('attach', slug, '--as', '@writer.'))

    def test_a_comment_reaches_its_reader_once_and_again_after_a_release(self):
        slug = self.publish()['slug']
        self.assertIn(f'no comments for @reader on {slug} within 0s', self.shown('wait', slug, '--as', '@reader', '--timeout', '0'))
        for_writer = self.service.add_comment(slug, 'Tighten this', anchor={'selector': '#headline', 'quote': 'Quarterly review'})
        for_reader = self.service.add_comment(slug, '@reader please look')
        for text in (f'[{for_writer["id"]}]', 'on: Quarterly review', 'at: #headline', 'Tighten this'):
            self.assertIn(text, self.shown('comments', slug))
        self.assertEqual([item['id'] for item in self.answer('comments', slug, '--since', '1')['comments']], [for_reader['id']])

        def received(command, handle, *args):
            return [item['id'] for item in self.answer(command, slug, '--as', handle, *args)['comments']]
        self.assertEqual(received('inbox', '@writer'), [for_writer['id']])
        self.assertEqual(received('wait', '@reader', '--timeout', '0'), [for_reader['id']])
        self.assertIn('no new comments for @reader', self.shown('inbox', slug, '--as', '@reader'))
        self.assertIn('released', self.shown('release', for_reader['id'], '--as', '@reader'))
        self.assertEqual(received('inbox', '@reader'), [for_reader['id']])

        reply = self.answer('reply', for_writer['id'], 'Done in version 2', '--as', '@writer')
        self.assertEqual((reply['body'], reply['author']), ('Done in version 2', '@writer'))
        self.assertEqual(self.answer('resolve', for_writer['id'], '--as', '@owner')['status'], 'resolved')
        self.assertEqual([item['id'] for item in self.answer('comments', slug, '--open')['comments']], [for_reader['id']])
        self.assertEqual(self.shown('reopen', for_writer['id']).strip(), f'{for_writer["id"]}: open')

    def test_waiting_for_comments_is_not_a_change_of_the_page(self):
        slug = self.publish()['slug']
        record = self.folder / 'artifacts' / slug / 'artifact.json'
        record.write_text(json.dumps({**json.loads(record.read_text()), 'updated': '2026-01-01T00:00:00Z'}))
        self.answer('wait', slug, '--as', '@reader', '--timeout', '0')
        self.service.ask('POST', f'/v1/artifacts/{slug}/heartbeat', {'as': '@reader'})
        self.assertEqual(self.answer('show', slug)['updated'], '2026-01-01T00:00:00Z')

    def test_each_version_names_the_session_that_published_it(self):
        slug = self.publish('--session', 's-one')['slug']
        self.publish('--slug', slug, '--session', 's-two')
        self.assertEqual([version['session'] for version in self.answer('show', slug)['versions']], ['s-one', 's-two'])

    def test_a_record_from_before_sessions_still_reaches_its_writer(self):
        slug = self.publish('--session', 's-one')['slug']
        record = self.folder / 'artifacts' / slug / 'artifact.json'
        record.write_text(json.dumps({key: value for key, value in json.loads(record.read_text()).items()
                                      if key not in ('sessions', 'presence')}))
        sessions = self.answer('sessions', slug)
        self.assertEqual((sessions['handles'], [item['id'] for item in sessions['sessions']]), (['@writer'], ['s-one']))

    def test_a_client_cannot_make_itself_the_origin(self):
        slug = self.publish()['slug']
        attached = self.service.ask('POST', f'/v1/artifacts/{slug}/attach', {'as': '@reader', 'role': 'origin'})
        self.assertEqual(attached['session']['role'], 'attached')

    def test_a_field_that_is_not_text_is_refused_before_anything_is_written(self):
        for field in ('title', 'slug', 'note', 'as', 'session', 'cwd'):
            status, answer = call(self.service.base, 'POST', '/v1/publish', {'html': PAGE, field: 5},
                                  headers={'X-Artifacts-Client': '1'})
            self.assertEqual((status, answer['error'], answer['message']), (400, 'invalid_publish', f'{field} must be text'))
        self.assertEqual(self.answer('list')['artifacts'], [])


if __name__ == '__main__':
    unittest.main()
