"""Count first-round Gatekeeper outcomes from gh pr list --json comments on stdin."""
from collections import Counter
import json
import re
import sys


def first_round(pr):
    for comment in pr.get("comments", []):
        if (comment.get("author") or {}).get("login") not in {"github-actions", "github-actions[bot]"}:
            continue
        for raw in re.findall(r"<!-- pr-gatekeeper (.*?) -->", comment["body"], re.DOTALL):
            try:
                review = json.loads(raw)
            except ValueError:
                continue
            if isinstance(review, dict) and review.get("round") == 1:
                outcome = review.get("outcome")
                if outcome in ("MERGE", "HUMAN", "CHANGES"):
                    return outcome
    return "unknown"


if __name__ == "__main__":
    counts = Counter(first_round(pr) for pr in json.load(sys.stdin))
    known = sum(counts.values()) - counts["unknown"]
    report = {key: counts[key] for key in ("MERGE", "HUMAN", "CHANGES", "unknown")}
    report["first_pass_percent"] = round(100 * counts["MERGE"] / known, 1) if known else None
    print(json.dumps(report))
