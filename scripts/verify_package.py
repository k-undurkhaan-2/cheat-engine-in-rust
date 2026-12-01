"""Exercise the dual-runtime distribution, including its shared-console dispatcher."""
import argparse
import ctypes
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def ctrlc_worker(exe, pid, directory, version):
    root = Path(directory)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    # Test runners may inherit an ignore-Ctrl+C flag. Clear it before spawning
    # the scanner, then ignore only in this controlling helper after startup.
    assert kernel.SetConsoleCtrlHandler(None, False)
    source = root / "cancel.lua"
    source.write_text("local f=assert(io.open('ready','w')); f:write('ok'); f:close(); while true do end", encoding="utf-8")
    child = subprocess.Popen([exe, "--lua-version", version, "--pid", pid, "--json", "lua", str(source)], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 20
        while not (root / "ready").exists():
            if child.poll() is not None or time.monotonic() > deadline:
                raise AssertionError("Lua cancellation fixture did not start")
            time.sleep(0.02)
        assert kernel.SetConsoleCtrlHandler(None, True)
        assert kernel.GenerateConsoleCtrlEvent(0, 0)
        out, err = child.communicate(timeout=15)
        assert child.returncode != 0 and "cancel" in (out + err).lower(), (child.returncode, out, err)
        (root / "ctrlc.json").write_text(json.dumps({"verified": True, "exit_code": child.returncode}), encoding="utf-8")
    finally:
        if child.poll() is None:
            subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], capture_output=True, check=False)
        child.wait()


def main(package):
    package = Path(package).resolve()
    with tempfile.TemporaryDirectory(prefix="cer package with spaces ") as temporary:
        root = Path(temporary)
        for name in ("cer.exe", "cer-lua54.exe", "cer-test-target.exe", "cer-script-host.exe"):
            shutil.copy2(package / name, root / name)
        exe = root / "cer.exe"

        def run(*args, stdin=None, check=True):
            result = subprocess.run([str(exe), *map(str, args)], input=stdin, cwd=root, capture_output=True, text=True, timeout=30)
            if check:
                assert result.returncode == 0, (args, result.stdout, result.stderr)
            return result

        assert json.loads(run("--json", "runtime").stdout)["lua_version"] == "5.3"
        target = subprocess.Popen([str(root / "cer-test-target.exe")], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            info = json.loads(target.stdout.readline())
            for version in ("5.3", "5.4"):
                assert json.loads(run("--lua-version", version, "--json", "runtime").stdout)["lua_version"] == version
                assert version in run("--lua-version", version, "--json", stdin="runtime\nquit\n").stdout
                (root / "commands.txt").write_text("runtime\n", encoding="utf-8")
                assert version in run("--lua-version", version, "--json", "--commands", "commands.txt").stdout
                (root / "check.lua").write_text(f"assert(_VERSION == 'Lua {version}'); local f=assert(io.open('commands.txt')); f:close(); assert(readInteger({info['value']})==123456)", encoding="utf-8")
                run("--lua-version", version, "--pid", info["pid"], "--json", "lua", "check.lua")
                shutil.copy2(root / "check.lua", root / "--check.lua")
                run("--lua-version", version, "--pid", info["pid"], "--json", "lua", "--", "--check.lua")
                (root / "fail.lua").write_text("error('expected-package-error')", encoding="utf-8")
                failed = run("--lua-version", version, "--pid", info["pid"], "--json", "lua", "fail.lua", check=False)
                assert failed.returncode == 1 and "expected-package-error" in failed.stderr
            # A separate hidden console confines CTRL_C_EVENT to this fixture's
            # dispatcher/backend processes. It cannot interrupt the caller.
            startup = subprocess.STARTUPINFO()
            startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
            startup.wShowWindow = 0
            for version in ("5.3", "5.4"):
                directory = root / ("cancel-" + version)
                directory.mkdir()
                helper = subprocess.run([sys.executable, str(Path(__file__).resolve()), "--ctrlc-worker", str(exe), str(info["pid"]), str(directory), version], creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=startup, capture_output=True, text=True, timeout=45)
                assert helper.returncode == 0, (helper.stdout, helper.stderr)
                assert json.loads((directory / "ctrlc.json").read_text())["verified"]
        finally:
            target.terminate()
            target.wait(timeout=10)
            target.stdin.close()
            target.stdout.close()
        companion = root / "cer-lua54.exe"
        companion.rename(root / "saved.exe")
        missing = run("--lua-version", "5.4", "--json", "runtime", check=False)
        assert missing.returncode != 0 and "missing" in missing.stderr.lower()
        shutil.copy2(exe, companion)
        wrong = run("--lua-version", "5.4", "--json", "runtime", check=False)
        assert wrong.returncode != 0 and "mismatch" in wrong.stderr.lower()
        wrong_version = run("--lua-version", "5.3", "--lua-dispatched", "999:5.3", "--json", "runtime", check=False)
        assert wrong_version.returncode != 0 and "mismatch" in wrong_version.stderr.lower()
    print(json.dumps({"verified": True, "lua_versions": ["5.3", "5.4"], "spaces": True, "stdio_cwd_exit": True, "ctrl_c": True, "missing_and_mismatched_companions": True}))


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--ctrlc-worker":
        ctrlc_worker(*sys.argv[2:])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("package", nargs="?", default="target/dist/cer")
        main(parser.parse_args().package)
