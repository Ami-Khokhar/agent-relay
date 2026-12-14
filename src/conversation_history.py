"""Read-only, owner-facing projection of team and artifact conversations."""
import base64
import binascii
import hashlib
import json
import re
import sqlite3
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import urlsplit, quote

import artifact_store

_FIELDS = {'teamId', 'slug', 'threadId', 'surface', 'recipient', 'unreadOnly', 'limit', 'cursor'}
_ID = re.compile(r'^[A-Za-z0-9_@.:-]{1,256}$')
_SLUG = artifact_store.SLUG_RE
_KINDS = ('message', 'question', 'proposal', 'challenge', 'request', 'advice',
          'conclusion', 'user_question', 'user_answer')


def _validate(filters):
    if not isinstance(filters, dict) or set(filters) - _FIELDS:
        raise ValueError('invalid conversation filters')
    if any(not isinstance(v, str) or not v or len(v) > 2048 for v in filters.values()):
        raise ValueError('conversation filters must be nonempty strings')
    for field in ('teamId', 'threadId', 'recipient'):
        if field in filters and not _ID.fullmatch(filters[field]):
            raise ValueError('invalid ' + field)
    if 'slug' in filters and not _SLUG.fullmatch(filters['slug']):
        raise ValueError('invalid slug')
    if filters.get('surface', 'team') not in ('team', 'artifact'):
        raise ValueError('invalid surface')
    if filters.get('unreadOnly', 'false') not in ('true', 'false'):
        raise ValueError('invalid unreadOnly')
    raw_limit = filters.get('limit', '50')
    if not re.fullmatch(r'[0-9]{1,3}', raw_limit) or not 1 <= int(raw_limit) <= 200:
        raise ValueError('limit must be between 1 and 200')
    return int(raw_limit)


def _stamp(value):
    if isinstance(value, (int, float)):
        return float(value)
    try:
        parsed = datetime.fromisoformat(value.replace('Z', '+00:00'))
        return (parsed if parsed.tzinfo else parsed.replace(tzinfo=timezone.utc)).timestamp()
    except (ValueError, TypeError, AttributeError, OverflowError):
        return 0.0


def _artifact_slug(uri):
    # Only explicit local review URLs or artifact URIs establish a relationship.
    try:
        url = urlsplit(uri)
        if url.scheme == 'artifact' and not url.path and _SLUG.fullmatch(url.netloc):
            return url.netloc
        if url.scheme in ('http', 'https') and url.hostname in ('localhost', '127.0.0.1', '::1'):
            match = re.fullmatch(r'/a/([a-z0-9][a-z0-9-]{0,63})/?', url.path)
            return match.group(1) if match else None
    except (ValueError, TypeError):
        pass
    return None


def _teams(root):
    path = Path(root) / 'teams.sqlite3'
    if path.is_symlink() or not path.is_file():
        return [], {}
    db = sqlite3.connect('file:' + quote(str(path.absolute()), safe='/') + '?mode=ro', uri=True)
    db.row_factory = sqlite3.Row
    try:
        db.execute('PRAGMA query_only=ON')
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        if not {'events', 'artifacts'} <= tables:
            return [], {}
        links = {}
        for row in db.execute('SELECT run_id, uri FROM artifacts'):
            slug = _artifact_slug(row['uri'])
            if slug:
                links.setdefault(slug, set()).add(row['run_id'])
        deliveries = {}
        if 'deliveries' in tables:
            for d in db.execute('SELECT event_id,recipient,acknowledged FROM deliveries'):
                deliveries.setdefault(d['event_id'], []).append({'recipient': d['recipient'], 'acknowledged': d['acknowledged']})
        questions = {}
        if 'user_questions' in tables:
            questions = {r['event_id']: r['answer_event_id'] for r in db.execute('SELECT * FROM user_questions')}
        result = []
        for e in db.execute('SELECT * FROM events ORDER BY seq'):
            if e['kind'] not in _KINDS:
                continue
            team, eid = e['run_id'], e['id']
            thread = e['thread_id'] or eid
            delivery = deliveries.get(eid, [])
            result.append({'id': 'team:{}:{}'.format(team, eid), 'threadId': thread,
                           'replyTo': thread if thread != eid else None, 'surface': 'team',
                           'author': e['actor'], 'recipients': [e['recipient']] if e['recipient'] else [],
                           'kind': e['kind'], 'body': e['body'], 'created': e['created'],
                           'context': {'teamId': team, 'assignmentId': e['assignment_id']},
                           'status': ('answered' if questions[eid] else 'pending') if eid in questions else None,
                           'delivery': delivery})
        return result, links
    finally:
        db.close()


def _artifacts(links):
    root = artifact_store.state_dir()
    if root.is_symlink() or not root.is_dir():
        return []
    result = []
    for child in root.iterdir():
        if not _SLUG.fullmatch(child.name) or child.is_symlink() or not child.is_dir():
            continue
        path = child / 'artifact.json'
        if path.is_symlink() or not path.is_file():
            continue
        with path.open(encoding='utf-8') as stream:
            artifact = json.load(stream)
        if not isinstance(artifact, dict) or artifact.get('slug') != child.name:
            continue
        artifact.setdefault('presence', {})
        for comment in artifact.get('comments', []):
            cid = comment['id']
            delivery = artifact_store.with_delivery(artifact, comment)['delivery']
            context = {'slug': child.name, 'teamIds': sorted(links.get(child.name, set())),
                       'version': comment.get('version'), 'anchor': comment.get('anchor')}
            common = {'threadId': cid, 'surface': 'artifact', 'recipients': comment.get('to', []),
                      'context': context, 'status': comment.get('status'), 'delivery': delivery}
            result.append(dict(common, id='artifact:{}:{}'.format(child.name, cid), replyTo=None,
                               author=comment.get('author'), kind='comment', body=comment.get('body'),
                               created=comment.get('created')))
            def replies(items, parent):
                for reply in items:
                    rid = reply['id']
                    result.append(dict(common, id='artifact:{}:{}'.format(child.name, rid), replyTo=parent,
                                       author=reply.get('author'), kind='reply', body=reply.get('body'),
                                       created=reply.get('created')))
                    replies(reply.get('replies', []), rid)
            replies(comment.get('replies', []), cid)
    return result


def list_conversations(state_dir, filters):
    """Return a stable, bounded page without changing delivery or store state."""
    limit = _validate(filters)
    fingerprint = hashlib.sha256(json.dumps({k: v for k, v in filters.items() if k not in ('cursor', 'limit')}, sort_keys=True).encode()).hexdigest()
    after = None
    if 'cursor' in filters:
        try:
            raw = filters['cursor']
            cursor = json.loads(base64.urlsafe_b64decode(raw + '=' * (-len(raw) % 4)))
            if cursor['filter'] != fingerprint or not isinstance(cursor['key'], list) or len(cursor['key']) != 2 or not isinstance(cursor['key'][0], (int, float)) or not isinstance(cursor['key'][1], str):
                raise ValueError()
            after = tuple(cursor['key'])
        except (ValueError, TypeError, KeyError, UnicodeError, binascii.Error):
            raise ValueError('invalid cursor') from None
    teams, links = _teams(state_dir)
    messages = teams + _artifacts(links)
    def selected(m):
        ctx = m['context']
        if filters.get('surface') and filters['surface'] != m['surface']:
            return False
        if filters.get('teamId') and filters['teamId'] != ctx.get('teamId') and filters['teamId'] not in ctx.get('teamIds', []):
            return False
        if filters.get('slug') and filters['slug'] != ctx.get('slug') and ctx.get('teamId') not in links.get(filters['slug'], set()):
            return False
        if filters.get('threadId') and filters['threadId'] != m['threadId']:
            return False
        recipient = filters.get('recipient')
        if recipient and recipient not in m['recipients']:
            return False
        if filters.get('unreadOnly') == 'true':
            delivery = [d for d in m['delivery'] if not recipient or d.get('recipient', d.get('handle')) == recipient]
            if m['surface'] == 'team':
                return any(d['acknowledged'] is None for d in delivery)
            return any(d['state'] in ('queued', 'waiting') for d in delivery)
        return True
    messages = [m for m in messages if selected(m)]
    messages.sort(key=lambda m: (_stamp(m['created']), m['id']))
    if after is not None:
        messages = [m for m in messages if (_stamp(m['created']), m['id']) > after]
    page = messages[:limit]
    next_cursor = None
    if len(messages) > limit:
        key = [_stamp(page[-1]['created']), page[-1]['id']]
        next_cursor = base64.urlsafe_b64encode(json.dumps({'filter': fingerprint, 'key': key}, separators=(',', ':')).encode()).decode().rstrip('=')
    return {'messages': page, 'nextCursor': next_cursor}
