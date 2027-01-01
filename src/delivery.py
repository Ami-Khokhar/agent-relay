"""Merge owner inbox deliveries from the native stores."""
import artifact_store


def request(store, action, body):
    if not isinstance(body, dict):
        raise ValueError('Expected an object')
    recipient = body.get('recipient')
    if not isinstance(recipient, str) or not recipient.strip() or recipient != recipient.strip():
        raise ValueError('Invalid recipient')
    recipient = recipient.removeprefix('@')
    if not recipient or recipient.startswith('@') or artifact_store.norm_handle(recipient) != '@' + recipient:
        raise ValueError('Invalid recipient')
    if action in ('peek', 'claim'):
        allowed = {'recipient', 'limit'} | ({'lease'} if action == 'claim' else set())
        limit, lease = body.get('limit', 50), body.get('lease', 30)
        if set(body) - allowed or isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 1000:
            raise ValueError('Invalid limit or fields')
        if isinstance(lease, bool) or not isinstance(lease, int) or not 2 <= lease <= 300:
            raise ValueError('Invalid lease')
        artifact_items = artifact_store.delivery_items('@' + recipient)
        if action == 'claim':
            leased = []

            def claim_artifact(source, event_id, seconds):
                receipt = artifact_store.claim_delivery(source, event_id, '@' + recipient, seconds)
                if receipt is not None:
                    leased.append((source, event_id, receipt))
                return receipt
            try:
                return {'items': store.claim_inbox(recipient, limit, lease, extra_items=artifact_items,
                                                   claim_extra=claim_artifact)}
            except Exception as exc:
                # Artifact files cannot join the team transaction, so their leases outlive its
                # rollback. The receipt limits each release to a lease this call took.
                kept = ''
                for source, event_id, receipt in leased:
                    try:
                        artifact_store.finish_delivery(source, event_id, '@' + recipient, receipt, 'release')
                    except Exception as error:  # noqa: BLE001 - still release the rest
                        kept += f'; {event_id} could not be released and returns when its lease expires: {error}'
                if kept:
                    raise RuntimeError(str(exc) + kept) from exc
                raise
        items = store.delivery_items(recipient, limit) + artifact_items
        items.sort(key=lambda item: (item['created'], item['surface'], str(item['id'])))
        result = []
        for item in items:
            source = item['context']['teamId' if item['surface'] == 'team' else 'slug']
            result.append(dict(item, sourceId=source))
            if len(result) == limit:
                break
        return {'items': result}
    if set(body) != {'recipient', 'surface', 'sourceId', 'id', 'receipt'} or body['surface'] not in ('team', 'artifact') or any(not isinstance(body[k], str) or not body[k] for k in ('sourceId', 'id', 'receipt')):
        raise ValueError('Invalid delivery')
    if body['surface'] == 'artifact' and not artifact_store.SLUG_RE.fullmatch(body['sourceId']):
        raise ValueError('Invalid source')
    adapter = store if body['surface'] == 'team' else artifact_store
    return {'ok': adapter.finish_delivery(body['sourceId'], body['id'], recipient if body['surface'] == 'team' else '@' + recipient, body['receipt'], action)}
