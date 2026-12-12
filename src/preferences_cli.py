"""Owner-facing delegation preferences commands."""
import argparse
import json
import os
import shlex
import sys

import delegation_preferences as store


def _print(value):
    # JSON escapes control characters from untrusted proposal and agent names.
    print(json.dumps(value, indent=2, ensure_ascii=True))


def _terminal():
    return sys.stdin.isatty() and sys.stdout.isatty()


def _read(prompt):
    value = input(prompt)
    if any(ord(c) < 32 or 127 <= ord(c) < 160 for c in value):
        raise ValueError("control characters are not allowed")
    return value


def _owner():
    if os.environ.get("AGENT_RELAY_PARENT_TASK_ID"):
        raise ValueError("delegated agents cannot change owner preferences")


def _confirm():
    _owner()
    if not _terminal():
        raise ValueError("changes require an interactive owner terminal")
    if _read('Type "yes" to confirm: ').strip() != "yes":
        raise ValueError("change cancelled")


def _scope(args):
    return dict(workspace=args.workspace, session_id=args.session, task_id=args.task)


def _agents():
    import server
    try:
        return sorted(server.load_registry(str(server.config_path())))
    except (OSError, ValueError):
        return []


def wizard(initial=False):
    _owner()
    if initial and store.configured():
        return
    if initial and _terminal():
        while True:
            try:
                return _wizard_interactive(initial=True)
            except (EOFError, KeyboardInterrupt):
                print("\nPreferences setup skipped. Run 'agent-relay preferences configure' later.")
                return
            except ValueError as exc:
                print("Could not save preferences: " + json.dumps(str(exc), ensure_ascii=True))
                print("Try again, or press Ctrl-D to skip preferences setup.")
    return _wizard_interactive(initial)


def _wizard_interactive(initial=False):
    if not _terminal():
        if initial and not store.configured():
            store.set_policy({"profile": "medium"})
            print("Delegation preferences initialized to Medium.")
            return
        raise ValueError("configuration requires an interactive owner terminal")
    if initial and store.configured():
        return
    print("Choose how readily to delegate. Limits are concurrency / tasks / depth; timeout, retries, reviewers:")
    print("  Conservative: explicit delegation; 1 / 2 / 0; 5 min, 0 retries, 0 reviewers")
    print("  Medium: balanced delegation; 3 / 6 / 1; 15 min, 1 retry, 1 reviewer")
    print("  Aggressive: proactive delegation; 6 / 15 / 2; 30 min, 2 retries, 2 reviewers")
    choice = _read("Press Enter for Medium, or type conservative, aggressive, or customize: ").strip().lower()
    changes = {}
    if choice == "customize":
        choice = _read("Profile [medium]: ").strip().lower() or "medium"
        agents = _agents()
        _print({"registeredAgents": agents})
        routing = {}
        for tier in ("light", "scoped", "review"):
            agent = _read(f"Agent for {tier} (Enter to keep default): ").strip()
            if agent:
                if agent not in agents:
                    raise ValueError("agent must be registered")
                routing[tier] = agent
        if routing:
            changes["routing"] = routing
        for field, label, multiplier in (("concurrency", "Concurrent agents", 1),
                                         ("maxTasks", "Maximum tasks", 1),
                                         ("maxDepth", "Maximum delegation depth", 1),
                                         ("timeoutMs", "Timeout in minutes", 60000),
                                         ("retries", "Retries", 1),
                                         ("reviewers", "Reviewers", 1)):
            value = _read(f"{label} (Enter for profile default): ").strip()
            if value:
                try:
                    changes[field] = int(value) * multiplier
                except ValueError:
                    raise ValueError(label + " must be an integer")
        guidance = _read("Optional delegation guidance (Enter to skip): ").strip()
        if guidance:
            changes["guidance"] = guidance
    choice = choice or "medium"
    if choice not in ("conservative", "medium", "aggressive"):
        raise ValueError("profile must be conservative, medium, or aggressive")
    changes["profile"] = choice
    _print(changes)
    # The first-run default is intentionally a one-Enter choice; subsequent
    # changes and customization need explicit confirmation.
    if not initial or changes != {"profile": "medium"}:
        _confirm()
    store.set_policy(changes)
    print("Delegation preferences saved.")


def main(argv):
    parser = argparse.ArgumentParser(prog="agent-relay preferences", description="View and manage owner delegation preferences.")
    commands = parser.add_subparsers(dest="command")
    for name, help_text in (("show", "show effective preferences"), ("set", "set a field"), ("reset", "reset a scope")):
        sub = commands.add_parser(name, help=help_text)
        sub.add_argument("--workspace", help="workspace scope")
        sub.add_argument("--session", help="session scope")
        sub.add_argument("--task", help="task scope")
        if name == "set":
            sub.add_argument("field", choices=("profile", "mode", "concurrency", "maxTasks", "maxDepth", "timeoutMs", "retries", "reviewers", "routing", "guidance"))
            sub.add_argument("value", help="value (JSON for numbers, lists, or routing objects)")
    for name in ("wizard", "configure", "proposals", "history"):
        commands.add_parser(name, help={"wizard": "configure preferences", "configure": "configure preferences", "proposals": "list pending proposals", "history": "show changes"}[name])
    for name in ("approve", "dismiss"):
        sub = commands.add_parser(name, help=name + " a proposal")
        sub.add_argument("proposal_id")
    args = parser.parse_args(argv)
    try:
        if args.command is None:
            if store.configured():
                policy = store.effective()
                print("Delegation preferences: " + policy["profile"].capitalize() + " (" + policy["mode"] + ")")
                print(f"Limits: {policy['concurrency']} concurrent agents, {policy['maxTasks']} tasks, depth {policy['maxDepth']}.")
            else:
                print("Delegation preferences: unconfigured; legacy behavior remains active.")
            pending = sum(not proposal["stale"] for proposal in store.pending_proposals())
            print(f"Proposals ready for review: {pending}.")
            print("Run 'agent-relay preferences proposals' to review proposals or 'agent-relay preferences configure' to change preferences.")
            print("Run 'agent-relay preferences --help' for all commands.")
        elif args.command == "show":
            scope = _scope(args)
            if store.configured(**scope):
                _print({"configured": True, **store.effective(**scope)})
            else:
                _print({"configured": False, "message": "Legacy behavior remains active; configure preferences to enable a policy."})
        elif args.command in ("wizard", "configure"):
            wizard()
        elif args.command == "set":
            try:
                value = json.loads(args.value)
            except json.JSONDecodeError:
                value = args.value
            changes = {args.field: value}
            _print({"scope": _scope(args), "changes": changes})
            _confirm()
            _print(store.set_policy(changes, **_scope(args)))
        elif args.command == "reset":
            _print({"resetScope": _scope(args)})
            _confirm()
            _print(store.reset_policy(**_scope(args)))
        elif args.command == "history":
            _print(store.history())
        elif args.command == "proposals":
            reviews = store.pending_proposals()
            for proposal in reviews:
                proposal_id = shlex.quote(proposal["id"])
                proposal["dismissCommand"] = "agent-relay preferences dismiss " + proposal_id
                if not proposal["stale"]:
                    proposal["approveCommand"] = "agent-relay preferences approve " + proposal_id
            _print(reviews)
        else:
            proposal = next((p for p in store.proposals() if p["id"] == args.proposal_id and p["status"] == "pending"), None)
            if proposal is None:
                raise ValueError("proposal not found or already decided")
            _print({"action": args.command, **(store.preview(args.proposal_id) if args.command == "approve" else {"proposal": proposal})})
            _confirm()
            _print(getattr(store, args.command)(args.proposal_id))
    except (ValueError, OSError, EOFError) as exc:
        print("error: " + json.dumps(str(exc), ensure_ascii=True), file=sys.stderr)
        return 2
    return 0
