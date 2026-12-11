from pathlib import Path

from tools.qoderwork_offboard import run, write_reports


def make_install(home: Path) -> Path:
    root = home / ".config" / "Qoderwork"
    root.mkdir(parents=True)
    (root / "config.json").write_text('{"model": "gpt"}', encoding="utf-8")
    (root / "auth_token").write_text("secret-value", encoding="utf-8")
    return root


def test_dry_run_exports_without_removing_and_lists_credentials(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    source = make_install(home)
    backup = tmp_path / "backup"
    report, secrets = run(home, backup, apply=False)

    assert report["apply"] is False
    assert len(report["items"]) == 1
    assert report["items"][0]["action"] == "exported"
    assert source.exists()
    assert (backup / "files" / ".config" / "Qoderwork" / "config.json").exists()
    assert any(path.endswith("auth_token") for path in secrets)


def test_apply_moves_the_install_and_a_second_run_is_idempotent(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    source = make_install(home)
    backup = home / ".qoderwork-offboard" / "run-1"
    report, _ = run(home, backup, apply=True)

    assert report["apply"] is True
    assert report["items"][0]["action"] == "removed"
    assert not source.exists()
    assert (backup / "files" / ".config" / "Qoderwork" / "config.json").exists()

    second, _ = run(home, backup, apply=True)
    assert second["items"] == []


def test_reports_are_written_and_never_include_secret_values(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    make_install(home)
    backup = tmp_path / "backup"
    report, secrets = run(home, backup, apply=False)
    json_path, markdown_path = write_reports(report, backup, secrets)

    text = json_path.read_text(encoding="utf-8") + markdown_path.read_text(encoding="utf-8")
    assert "auth_token" in text
    assert "secret-value" not in text
    assert "Revoke" in markdown_path.read_text(encoding="utf-8")
    assert json_path.exists() and markdown_path.exists()
