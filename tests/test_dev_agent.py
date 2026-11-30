from __future__ import annotations

from pathlib import Path

from apps.dev_agent.reviewer import review_paths


def test_network_timeout_rule_detects_urllib_import_forms(tmp_path: Path) -> None:
    (tmp_path / "network.py").write_text(
        "import urllib.request\n"
        "import urllib.request as urlrequest\n"
        "from urllib.request import urlopen as open_url\n"
        "def fetch():\n"
        "    urllib.request.urlopen('https://example.test/a')\n"
        "    urlrequest.urlopen('https://example.test/b')\n"
        "    open_url('https://example.test/c')\n"
        "    urllib.request.urlopen('https://example.test/d', timeout=3)\n"
    )
    findings = [
        item for item in review_paths(tmp_path).findings
        if item.rule == "missing-network-timeout"
    ]
    assert [item.line for item in findings] == [5, 6, 7]


def test_network_timeout_rule_ignores_unrelated_get_methods(tmp_path: Path) -> None:
    (tmp_path / "models.py").write_text(
        "def lookup(payload, queryset):\n"
        "    payload.get('name')\n"
        "    queryset.get(pk=1)\n"
    )
    findings = [
        item for item in review_paths(tmp_path).findings
        if item.rule == "missing-network-timeout"
    ]
    assert findings == []


def test_test_assertions_and_marker_strings_are_not_reported(tmp_path: Path) -> None:
    tests = tmp_path / "tests"
    tests.mkdir()
    (tests / "test_sample.py").write_text(
        "assert True\n"
        "value = 'TODO: this is data, not a comment'\n"
    )
    rules = {item.rule for item in review_paths(tmp_path).findings}
    assert "assert-for-validation" not in rules
    assert "unfinished-marker" not in rules


def test_unfinished_markers_are_reported_only_in_comments(tmp_path: Path) -> None:
    (tmp_path / "sample.py").write_text(
        "value = 'FIXME is literal text'\n"
        "# TODO: add a timeout\n"
    )
    findings = [
        item for item in review_paths(tmp_path).findings
        if item.rule == "unfinished-marker"
    ]
    assert len(findings) == 1
    assert findings[0].line == 2
