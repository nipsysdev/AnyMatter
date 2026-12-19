from pathlib import Path
import subprocess

import dev_sign


class FakeCompleted:
    def __init__(self, returncode=0, stdout=""):
        self.returncode = returncode
        self.stdout = stdout


class FakeProcess:
    def __init__(self, returncode=0, never_exits=False):
        self.returncode = returncode
        self.never_exits = never_exits
        self.killed = False

    def poll(self):
        return None if self.never_exits else self.returncode

    def kill(self):
        self.killed = True


class FakeSubprocess:
    """Records every subprocess.run/Popen call and answers by command name."""

    def __init__(self, monkeypatch, results, popen=None):
        self.calls = []
        self.results = results
        self.popen = popen or (lambda command: FakeProcess())
        monkeypatch.setattr(dev_sign.subprocess, "run", self.run)
        monkeypatch.setattr(dev_sign.subprocess, "Popen", self.popen_record)
        monkeypatch.setattr(dev_sign.time, "sleep", lambda seconds: None)

    def run(self, command, **kwargs):
        self.calls.append(command)
        self.materialize_outputs(command)
        result = self.results(command)
        if result.returncode != 0 and kwargs.get("check"):
            raise subprocess.CalledProcessError(result.returncode, command)
        return result

    def materialize_outputs(self, command):
        # Copy the real openssl req behavior: the key and cert files exist
        # after the call, whatever the script does with them next.
        if command[:2] != ["openssl", "req"]:
            return
        for flag in ("-keyout", "-out"):
            Path(command[command.index(flag) + 1]).write_bytes(b"")

    def popen_record(self, command):
        self.calls.append(command)
        return self.popen(command)

    def commands(self, name):
        return [command for command in self.calls if command[0] == name]

    def ran(self, *expected):
        return any(tuple(command[: len(expected)]) == expected for command in self.calls)


def identity_listing(sha1="a" * 40, name=dev_sign.IDENTITY, suffix=""):
    return f'   1) {sha1} "{name}"{suffix}\n'


def always(results_by_name):
    def results(command):
        return results_by_name.get(command[0], FakeCompleted())
    return results


def make_binary(monkeypatch, tmp_path):
    binary = tmp_path / "anymatter"
    binary.write_bytes(b"MZ")
    binary.chmod(0o755)
    monkeypatch.setattr(dev_sign, "DEBUG_BINARY", binary)
    return binary


def capture_exit_code(action):
    try:
        action()
    except SystemExit as exit_code:
        return exit_code.code
    return None


def test_have_identity_matches_full_line_with_trust_annotation(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing(suffix=" (CSSMERR_TP_NOT_TRUSTED)")),
    }))
    assert dev_sign.have_identity() is True


def test_have_identity_rejects_a_certificate_whose_cn_merely_contains_the_name(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing(name="AnyMatter Dev Staging")),
    }))
    assert dev_sign.have_identity() is False


def test_have_identity_rejects_a_name_missing_from_the_listing(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing(name="Apple Development: someone")),
    }))
    assert dev_sign.have_identity() is False


def test_have_identity_is_false_when_the_listing_fails(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(1, ""),
    }))
    assert dev_sign.have_identity() is False


def test_default_keychain_strips_only_surrounding_quotes(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, ' "/Users/xav/Library/Keychains/my keychain.db"\n'),
    }))
    assert dev_sign.default_keychain() == "/Users/xav/Library/Keychains/my keychain.db"


def test_default_keychain_falls_back_when_the_query_fails(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(1, ""),
    }))
    assert dev_sign.default_keychain() == str(dev_sign.FALLBACK_KEYCHAIN)


def test_default_keychain_falls_back_when_the_query_prints_nothing(monkeypatch):
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, "  \n"),
    }))
    assert dev_sign.default_keychain() == str(dev_sign.FALLBACK_KEYCHAIN)


def test_existing_identity_is_reused_and_still_signs(monkeypatch, tmp_path, capsys):
    make_binary(monkeypatch, tmp_path)
    fake = FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing()),
    }))
    dev_sign.main()
    assert fake.commands("openssl") == []
    assert fake.ran("codesign", "--force", "--sign", dev_sign.IDENTITY)
    assert fake.ran("codesign", "--verify", "--verbose=2")
    assert fake.ran("codesign", "-dv", "--verbose=2")
    assert fake.ran("codesign", "-d", "-r-")
    assert f"signing identity '{dev_sign.IDENTITY}' already present" in capsys.readouterr().out


def test_first_run_mints_the_identity_with_the_expected_commands(monkeypatch, tmp_path, capsys):
    make_binary(monkeypatch, tmp_path)
    config_contents = {}
    real_write_text = Path.write_text

    def record_write_text(path, text, **kwargs):
        config_contents[str(path)] = text
        return real_write_text(path, text, **kwargs)

    monkeypatch.setattr(Path, "write_text", record_write_text)
    find_identity_calls = {"count": 0}
    captured = {}

    def popen(command):
        captured["import"] = command
        return FakeProcess(0)

    def results(command):
        if command[:2] == ["security", "find-identity"]:
            find_identity_calls["count"] += 1
            if find_identity_calls["count"] == 1:
                return FakeCompleted(1, "")
            return FakeCompleted(0, identity_listing())
        return FakeCompleted(0)

    fake = FakeSubprocess(monkeypatch, results, popen=popen)
    dev_sign.main()

    openssl_calls = fake.commands("openssl")
    req_command = openssl_calls[0]
    assert req_command[:6] == ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes"]
    assert req_command[req_command.index("-days") + 1] == "3650"
    config_path = req_command[req_command.index("-config") + 1]
    assert "CN = AnyMatter Dev" in config_contents[config_path]
    assert "codeSigning" in config_contents[config_path]

    pkcs12 = openssl_calls[1]
    assert pkcs12[:3] == ["openssl", "pkcs12", "-export"]
    import_pass = pkcs12[pkcs12.index("-passout") + 1].removeprefix("pass:")
    assert import_pass

    import_command = captured["import"]
    assert import_command[:2] == ["security", "import"]
    assert import_command[import_command.index("-P") + 1] == import_pass
    assert import_command[import_command.index("-k") + 1]
    assert import_command[import_command.index("-T") + 1] == dev_sign.CODESIGN_BIN

    assert fake.ran("codesign", "--force", "--sign", dev_sign.IDENTITY)
    assert f"created signing identity '{dev_sign.IDENTITY}'" in capsys.readouterr().out


def test_import_failure_fails_loudly(monkeypatch, tmp_path, capsys):
    make_binary(monkeypatch, tmp_path)
    FakeSubprocess(
        monkeypatch,
        always({"security": FakeCompleted(1, "")}),
        popen=lambda command: FakeProcess(1),
    )
    assert capture_exit_code(dev_sign.main) == 1
    assert "importing the signing identity into the keychain failed" in capsys.readouterr().err


def test_import_timeout_kills_the_prompt_and_exits(monkeypatch, tmp_path, capsys):
    make_binary(monkeypatch, tmp_path)
    processes = []

    def popen(command):
        process = FakeProcess(never_exits=True)
        processes.append(process)
        return process

    FakeSubprocess(
        monkeypatch,
        always({"security": FakeCompleted(1, "")}),
        popen=popen,
    )
    assert capture_exit_code(dev_sign.main) == 1
    assert processes[0].killed
    stderr = capsys.readouterr().err
    assert "120" in stderr
    assert "deno task dev:sign" in stderr


def test_identity_absent_after_import_times_out(monkeypatch, tmp_path, capsys):
    make_binary(monkeypatch, tmp_path)
    FakeSubprocess(
        monkeypatch,
        always({"security": FakeCompleted(1, "")}),
        popen=lambda command: FakeProcess(0),
    )
    assert capture_exit_code(dev_sign.main) == 1
    stderr = capsys.readouterr().err
    assert "did not appear in the keychain within 60s" in stderr
    assert "deno task dev:sign" in stderr


def test_missing_debug_binary_fails_before_signing(monkeypatch, tmp_path, capsys):
    monkeypatch.setattr(dev_sign, "DEBUG_BINARY", tmp_path / "anymatter")
    FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing()),
    }))
    assert capture_exit_code(dev_sign.main) == 1
    assert "not found" in capsys.readouterr().err


def test_signing_runs_the_full_sign_then_verify_sequence_in_order(monkeypatch, tmp_path):
    binary = make_binary(monkeypatch, tmp_path)
    fake = FakeSubprocess(monkeypatch, always({
        "security": FakeCompleted(0, identity_listing()),
    }))
    dev_sign.main()
    codesign_calls = fake.commands("codesign")
    assert codesign_calls[0] == ["codesign", "--force", "--sign", dev_sign.IDENTITY, str(binary)]
    assert codesign_calls[1] == ["codesign", "--verify", "--verbose=2", str(binary)]
    assert codesign_calls[2] == ["codesign", "-dv", "--verbose=2", str(binary)]
    assert codesign_calls[3] == ["codesign", "-d", "-r-", str(binary)]


def test_a_failed_post_sign_verify_exits_with_codesign_status(monkeypatch, tmp_path):
    make_binary(monkeypatch, tmp_path)

    def results(command):
        if command[:3] == ["codesign", "--verify", "--verbose=2"]:
            return FakeCompleted(64)
        if command[0] == "security":
            return FakeCompleted(0, identity_listing())
        return FakeCompleted(0)

    FakeSubprocess(monkeypatch, results)
    assert capture_exit_code(dev_sign.main) == 64
