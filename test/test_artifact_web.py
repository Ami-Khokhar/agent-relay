"""Follow-up coverage for the review page and overlay (#444, #426, #431).

The browser scripts are dependency-free source assets; the assertions here pin
the contracts the reviewer relies on, alongside the server-side substitution.
"""
from __future__ import annotations

import os
import unittest

try:
    from test_artifacts import PAGE, ROOT, Artifacts
except ImportError:  # pragma: no cover - direct module run
    from test.test_artifacts import PAGE, ROOT, Artifacts

WEB = os.path.join(ROOT, "src", "artifacts_web")


def asset(name):
    with open(os.path.join(WEB, name), "r", encoding="utf-8") as handle:
        return handle.read()


class ArtifactWebTests(unittest.TestCase):
    def setUp(self):
        self.service = Artifacts()

    def tearDown(self):
        self.service.stop()

    def test_review_page_does_not_expand_markers_inside_the_title(self):
        status, artifact = self.service.json(
            "POST", "/v1/publish",
            {"html": PAGE, "title": "Debug __FRAME__ and __SLUG__ behaviour"})
        self.assertEqual(status, 201)
        slug = artifact["slug"]
        _, page = self.service.text(f"/a/{slug}")
        self.assertIn("<title>Debug __FRAME__ and __SLUG__ behaviour · review</title>", page)
        self.assertEqual(page.count(f"{self.service.content}/a/{slug}"), 1,
                         "the content URL appears only in the frame, not the title")

    def test_a_stale_pick_and_a_version_switch_keep_the_draft(self):
        view = asset("view.html")
        self.assertIn("if (data.version !== state.version) return;", view)
        self.assertIn("function switchVersion(next)", view)
        self.assertIn("switchVersion(Number(event.target.value) || state.version);", view)
        handler = view.split('getElementById("version").addEventListener("change"', 1)[1]
        handler = handler.split("});", 1)[0]
        self.assertNotIn("closeComposer", handler, "a version switch keeps the draft")
        self.assertIn('if (option.handle !== "@owner")', view)
        self.assertIn("Status changed, but refreshing the comments failed", view)
        self.assertIn("Reply sent, but refreshing the comments failed", view)

    def test_polls_skip_unchanged_comments_and_versions(self):
        view = asset("view.html")
        self.assertIn("signature === lastCommentsSignature", view)
        self.assertIn("signature !== versionsSignature", view)
        self.assertIn("initialFrameSrc !== base + \"?review=1\"", view,
                      "the first paint uses the markup frame instead of navigating twice")
        self.assertIn('state.version >= state.artifact.currentVersion', view)
        self.assertIn("badge.hidden = state.only || !newer", view)

    def test_frame_data_is_not_interpolated_into_a_selector(self):
        view = asset("view.html")
        self.assertNotIn("""querySelector('[data-id="' + data.id""", view)
        self.assertIn('getAttribute("data-id") === String(data.id)', view)

    def test_overlay_normalizes_the_parent_origin_and_fails_closed(self):
        overlay = asset("overlay.js")
        self.assertIn("new URL(rawParent, window.location.href).origin", overlay)
        self.assertNotIn("window.location.origin : \"\"", overlay)
        self.assertIn("if (!SLUG || !cfg.parent || window.parent === window) return;", overlay)
        self.assertIn("event.origin !== cfg.parent || event.source !== window.parent", overlay)

    def test_overlay_ends_a_pending_highlight_before_marking_and_skips_a_repeat_draw(self):
        overlay = asset("overlay.js")
        self.assertIn("if (highlightEl === event.target) endHighlight();", overlay)
        self.assertIn("if (signature === lastDraw) return;", overlay)


if __name__ == "__main__":
    unittest.main()
