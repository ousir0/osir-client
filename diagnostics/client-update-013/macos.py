"""Verify the signed auto-update in a clean GitHub-hosted macOS login session."""
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import signal
import sqlite3
import subprocess
import sys
import time


def run(*args, **kwargs):
    kwargs.setdefault("timeout", 45)
    return subprocess.run(args, check=True, **kwargs)


def stage(message):
    print(message, flush=True)


def hash_of(path):
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


assert sys.platform == "darwin" and os.environ.get("GITHUB_ACTIONS") == "true"
arch, scenario, candidate_dir, schema = sys.argv[1:]
assert arch in {"aarch64", "x86_64"} and scenario in {"ordinary", "schema31"}
assert os.uname().machine == {"aarch64": "arm64", "x86_64": "x86_64"}[arch]
platform = f"darwin-{arch}"
sources = Path(__file__).resolve().parent
pin = json.loads((sources / "baselines-018.json").read_text())[scenario]
base_release, base_version = pin["release"], pin["version"]
baseline_artifact = pin["artifacts"][platform]
source_head, source_sha = (os.environ[key] for key in ("OSIR_SOURCE_HEAD", "OSIR_SOURCE_SHA256"))
assert re.fullmatch(r"[a-f0-9]{40}", source_head)
assert re.fullmatch(r"[a-f0-9]{64}", source_sha)

root = Path(os.environ["RUNNER_TEMP"]).resolve() / "osir-real-update"
out = Path(os.environ["RUNNER_TEMP"]).resolve() / "osir-update-evidence"
database = Path.home() / ".osir_client/osir_client.db"
assert not database.parent.exists(), "Existing application data in runner profile"
assert subprocess.run(["pgrep", "-x", "osir_client"]).returncode == 1, "Existing app process"
root.mkdir(mode=0o700)
out.mkdir(mode=0o700)

preflight = candidate_dir == "-"
public = os.environ.get("OSIR_PUBLIC_FEED") == "true"
assert not (public and preflight)
target = f"{arch}-apple-darwin"
archive = root / "baseline.tar.gz"
objects = "https://osirvedio.cn-nb1.rains3.com/osir-client/releases"
stage(f"Downloading the production {arch} baseline")
run("curl", "--fail", "--silent", "--show-error", "--max-time", "420", "--speed-limit", "1024", "--speed-time", "90",
    "--output", archive, f"{objects}/{base_release}/{baseline_artifact['name']}",
    timeout=430)
assert archive.stat().st_size == baseline_artifact["bytes"]
assert hash_of(archive) == baseline_artifact["sha256"]
run("tar", "-xzf", archive, "-C", root)
app = root / "OSIR Client.app"
binary = app / "Contents/MacOS/osir_client"
assert binary.is_file()
run("codesign", "--verify", "--deep", "--strict", app)

if preflight:
    candidate = archive
    signature = "YWNjZXB0YW5jZQ=="
else:
    files = Path(candidate_dir).resolve()
    manifest = json.loads((files / f"manifest-{arch}.json").read_text())
    assert (manifest["version"], manifest["channel"], manifest["target"]) == ("0.1.18", "prod", target)
    provenance = manifest["sourceProvenance"]
    assert provenance["git"]["head"] == source_head
    assert provenance["sourceSha256"] == source_sha
    assert provenance["verifiedAtEnd"] is True
    expected_archive = manifest["updaterArtifact"]
    assert expected_archive["name"] == f"OSIR-Client-prod-0.1.18-{target}.app.tar.gz"
    candidate = files / expected_archive["name"]
    assert candidate.stat().st_size == expected_archive["bytes"]
    assert hash_of(candidate) == expected_archive["sha256"]
    signature = candidate.with_name(candidate.name + ".sig").read_text().strip()
    expected_exe = manifest["mainExecutableArtifact"]["sha256"]

clicker, window_probe = (root / name for name in ("click", "probe"))
stage("Building the native UI probes")
run("swiftc", sources / "macos-click.swift", "-o", clicker, timeout=150)
run("swiftc", sources / "macos-window.swift", "-o", window_probe, timeout=150)

host = "osirclaw.com"
if not public:
    ca = root / "ca.pem"
    ca_key = root / "ca-key.pem"
    server_key, server_cert, csr = (root / name for name in ("server-key.pem", "server.pem", "server.csr"))
    extensions = root / "extensions.cnf"
    ext_contents = f"subjectAltName=DNS:{host}\nextendedKeyUsage=serverAuth\nkeyUsage=digitalSignature,keyEncipherment\n"
    extensions.write_text(ext_contents)
    ca_config = root / "ca.cnf"
    ca_config.write_text("[req]\ndistinguished_name=dn\nx509_extensions=ca\nprompt=no\n"
                         "[dn]\nCN=OSIR disposable update acceptance CA\n"
                         "[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n")
    run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "2",
        "-config", ca_config, "-keyout", ca_key, "-out", ca)
    run("openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", f"/CN={host}",
        "-keyout", server_key, "-out", csr)
    run("openssl", "x509", "-req", "-sha256", "-days", "2", "-in", csr, "-CA", ca,
        "-CAkey", ca_key, "-CAcreateserial", "-extfile", extensions, "-out", server_cert)
    keychain = "/Library/Keychains/System.keychain"
    ca_hash = run("openssl", "x509", "-noout", "-fingerprint", "-sha1", "-in", ca,
                  capture_output=True, text=True).stdout.strip().split("=", 1)[1].replace(":", "")
    assert re.fullmatch(r"[A-F0-9]{40}", ca_hash)
hosts = Path("/etc/hosts")
original_hosts = hosts.read_bytes()
assert host.encode() not in original_hosts
app_log = (out / "app.log").open("wb")
feed_log = (out / "feed.log").open("wb")
baseline = old = feed_proc = None
new_pid = None
installed_ca = rewrote_hosts = False


def window(pid):
    data = run(window_probe, str(pid), "com.osir.client", capture_output=True, text=True)
    result = json.loads(data.stdout)
    return result if result["bundlePath"] == str(app) and result["windows"] and not result["otherInstancePids"] else None


def database_check(mode):
    run(sys.executable, sources / "database.py", mode, database, schema, scenario)


def terminate(process):
    if process and process.poll() is None:
        process.terminate()
        process.wait(timeout=15)


try:
    if scenario == "ordinary":
        stage("Opening the production baseline to initialize the database")
        baseline = subprocess.Popen([binary], stdout=app_log, stderr=app_log)
        schema_version = None
        for _ in range(90):
            assert baseline.poll() is None
            if database.exists():
                with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as conn:
                    schema_version = conn.execute("pragma user_version").fetchone()
                if schema_version == (31,) and window(baseline.pid):
                    break
            time.sleep(1)
        else:
            raise AssertionError(
                f"The {base_version} baseline did not initialize schema 31 and open a window (schema: {schema_version})"
            )
        terminate(baseline)
    database_check("prepare")
    if public:
        stage("Checking the public OSIR feed before driving the actual updater")
        feed = json.loads(run("curl", "--fail", "--silent", "--show-error", "--max-time", "35",
                              f"https://{host}/api/v1/osir-client/updater/prod.json", capture_output=True).stdout)
        assert feed["version"] == "0.1.18"
        assert feed["platforms"][platform]["signature"] == signature
        assert feed["platforms"][platform]["url"] == f"https://{host}/api/v1/osir-client/download/prod-0.1.18/{platform}/updater"
    else:
        stage("Trusting the isolated test feed's certificate")
        run("sudo", "-n", "security", "add-trusted-cert", "-d", "-r", "trustRoot", "-k", keychain, ca)
        installed_ca = True
        run("sudo", "-n", "tee", "-a", hosts, input=f"\n127.0.0.1 {host}\n".encode(), stdout=subprocess.DEVNULL)
        rewrote_hosts = True
        run("sudo", "-n", "dscacheutil", "-flushcache")
        feed_env = [
            f"UPDATER_SIGNATURE={signature}",
            f"OSIR_ACCEPTANCE_PLATFORM={platform}",
            f"OSIR_BASELINE_PREFLIGHT={int(preflight)}",
        ]
        feed_proc = subprocess.Popen(
            ["sudo", "-n", "env", *feed_env, sys.executable, sources / "local-feed.py", root, candidate],
            stdout=feed_log, stderr=feed_log,
        )
        for _ in range(20):
            assert feed_proc.poll() is None, "The isolated HTTPS feed stopped"
            response = subprocess.run(
                ["/usr/bin/curl", "--fail", "--silent", "--noproxy", "*", "--max-time", "4",
                 f"https://{host}/api/v1/osir-client/updater/prod.json"],
                capture_output=True,
            )
            if response.returncode == 0 and json.loads(response.stdout)["version"] == "0.1.18":
                break
            time.sleep(1)
        else:
            raise AssertionError("The isolated feed failed normal HTTPS validation")
    stage("Opening the production baseline and looking for the update button")
    env = {name: value for name, value in os.environ.items() if not name.lower().endswith("_proxy")}
    old = subprocess.Popen([binary], env=env, stdout=app_log, stderr=app_log)
    try:
        ui = run(clicker, str(old.pid), app, scenario, "inspect" if preflight else "click",
                 capture_output=True, text=True, timeout=105)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(error.stderr.strip()) from error
    report = {"passed": True, "publicFeed": public, "scenario": scenario, "platform": platform, "fromVersion": base_version,
              "button": ui.stdout.strip(), "oldPid": old.pid, "realUiClick": not preflight}
    if not preflight:
        stage("Waiting for the signed application to install and reopen")
        deadline = time.monotonic() + 420
        while time.monotonic() < deadline:
            if old.poll() is not None and binary.exists() and hash_of(binary) == expected_exe:
                rows = run("ps", "-axo", "pid=,command=", capture_output=True, text=True).stdout.splitlines()
                pids = [int(row.split(maxsplit=1)[0]) for row in rows
                        if len(row.split(maxsplit=1)) == 2 and row.split(maxsplit=1)[1] == str(binary)]
                if len(pids) == 1 and pids[0] != old.pid:
                    new_pid = pids[0]
                    result = window(new_pid)
                    if result:
                        break
            time.sleep(1)
        else:
            raise AssertionError("The expected signed application did not replace and reopen at the test path")
        if not public:
            assert "candidate fully sent" in (out / "feed.log").read_text()
        with (app / "Contents/Info.plist").open("rb") as plist:
            assert plistlib.load(plist)["CFBundleShortVersionString"] == "0.1.18"
        run("codesign", "--verify", "--deep", "--strict", app)
        database_check("verify")
        (out / "updated-window.json").write_text(json.dumps(result, indent=2))
        report.update(toVersion="0.1.18", newPid=new_pid, installedExecutableSha256=expected_exe,
                      sourceHead=source_head, sourceSha256=source_sha,
                      baselineSha256=baseline_artifact["sha256"], fixtureDataVerified=True,
                      updaterSha256=hash_of(candidate), automaticRestart=True,
                      sourceDatabaseBackupVerified=scenario == "schema31")
    run("screencapture", "-x", out / "window.png")
    (out / "result.json").write_text(json.dumps(report, indent=2))
    stage("Saved native updater evidence")
finally:
    stage("Stopping the test processes and restoring the runner's network settings")
    terminate(old)
    terminate(baseline)
    if new_pid and window(new_pid):
        os.kill(new_pid, signal.SIGTERM)
    if feed_proc and feed_proc.poll() is None:
        stage("Stopping the privileged HTTPS server")
        feed_pid = root / "feed.pid"
        if feed_pid.exists():
            pid = int(feed_pid.read_text())
            run("sudo", "-n", "kill", "-TERM", str(pid))
            feed_proc.wait(timeout=15)
        else:
            terminate(feed_proc)
    if rewrote_hosts:
        stage("Restoring the hosts file")
        run("sudo", "-n", "tee", hosts, input=original_hosts, stdout=subprocess.DEVNULL)
        run("sudo", "-n", "dscacheutil", "-flushcache")
    if installed_ca:
        stage("Removing the disposable feed CA")
        # The admin trust-settings removal can prompt in the runner's login session.
        # Remove the uniquely generated anchor by fingerprint. The hosted VM is discarded.
        run("sudo", "-n", "security", "delete-certificate", "-Z", ca_hash, keychain, timeout=20)
