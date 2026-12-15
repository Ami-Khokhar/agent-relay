"""Owner client for the merged delivery inbox."""
import argparse
import json
import os
import sys

import mcp_server


def main(argv, base_url):
    if mcp_server._worker_context() or "AGENT_RELAY_TEAM_TOKEN" in os.environ:
        raise ValueError("inbox is available only to the owner")
    parser = argparse.ArgumentParser(prog="agent-relay inbox", description="Peek at or claim deliveries. Keep claim receipts private; pass them to ack or release through stdin with --receipt-stdin.")
    parser.add_argument("action", choices=("peek", "claim", "ack", "release"))
    parser.add_argument("--as", dest="recipient", required=True)
    parser.add_argument("--limit", type=int)
    parser.add_argument("--lease", type=int)
    parser.add_argument("--surface", choices=("team", "artifact"))
    parser.add_argument("--source-id", dest="sourceId")
    parser.add_argument("--id")
    parser.add_argument("--receipt")
    parser.add_argument("--receipt-stdin", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    body = {"recipient": args.recipient}
    if args.action in ("peek", "claim"):
        if args.limit is not None:
            if args.limit < 1: parser.error("--limit must be positive")
            body["limit"] = args.limit
        if args.lease is not None:
            if args.action != "claim" or not 2 <= args.lease <= 300: parser.error("--lease requires claim and must be between 2 and 300 seconds")
            body["lease"] = args.lease
        if any((args.surface, args.sourceId, args.id, args.receipt, args.receipt_stdin)): parser.error("delivery fields require ack or release")
    else:
        if args.limit is not None or args.lease is not None: parser.error("--limit and --lease require peek or claim")
        if args.receipt and args.receipt_stdin: parser.error("choose one receipt source")
        receipt = sys.stdin.readline().strip() if args.receipt_stdin else args.receipt
        if not all((args.surface, args.sourceId, args.id, receipt)): parser.error("ack and release require --surface, --source-id, --id and a receipt")
        body.update(surface=args.surface, sourceId=args.sourceId, id=args.id, receipt=receipt)
    value = mcp_server._relay_request(base_url, "/v1/inbox/" + args.action, method="POST", body=body)
    print(json.dumps(value, indent=None if args.json else 2))
    return 0
