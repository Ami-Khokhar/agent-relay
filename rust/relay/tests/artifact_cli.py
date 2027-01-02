import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

from helper import Artifactd, artifactd_binary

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


if __name__ == '__main__':
    unittest.main()
