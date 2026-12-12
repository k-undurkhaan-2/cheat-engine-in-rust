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
import struct
import hashlib
import os
import zipfile
import queue
import threading


def verify_static(package):
    """Inspect package contents and PE imports without launching any executable."""
    root = Path(package).resolve()
    required = ["cer.exe", "cer-lua54.exe", "cer-script-host.exe", "cer-test-target.exe",
                "cer_injected_host.dll", "docs/phase5.md", "docs/phase6.md", "docs/phase7.md", "docs/aa-compatibility.md",
                "licenses/AsmTK-LICENSE.md", "licenses/AsmJit-LICENSE.md", "licenses/assembler-provenance.md",
                "examples/aa/code-cave.cea", "examples/aa/mixed.ct", "examples/aa/mixed.lua",
                "sdk/cer.hpp", "docs/phase4.md", "docs/dll-calls.md",
                "examples/dll/specs/add.json", "examples/dll/specs/buffers.json"]
    required += ["licenses/iced-x86-LICENSE.txt", "licenses/lazy_static-LICENSE-MIT.txt", "licenses/lazy_static-LICENSE-APACHE.txt"]
    required += ["examples/aa/phase7/" + name for name in
                 ("shared.cea", "reassemble.cea", "shared.lua", "compatibility.ct", "parts/entry.cea",
                  "parts/restore.cea", "parts/shared.cea", "parts/code/body.cea")]
    required += ["manifest.json", "docs/releases/0.7.1.md"]
    required += ["examples/aa/phase7/v0.7.1/" + name for name in
                 ("data.cea", "native.cea", "data.lua", "native.lua", "compatibility.ct",
                  "parts/schema.cea", "parts/data-enable.cea", "parts/data-disable.cea",
                  "assets/payload.bin", "assets/disabled.bin")]
    required += [f"examples/dll/bin/{name}.dll" for name in
                 ("ordinary", "cer-v1", "cer-v2", "cer-v3", "regions", "dependency", "dependent", "aa_fixture")]
    files = {}
    for name in required:
        data = (root / name).read_bytes()
        assert data, f"empty package file: {name}"
        item = {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        if name.endswith((".exe", ".dll")):
            assert data[:2] == b"MZ", name
            pe = struct.unpack_from("<I", data, 60)[0]
            assert data[pe:pe+4] == b"PE\0\0", name
            machine, count = struct.unpack_from("<HH", data, pe+4)
            assert machine == 0x8664, f"not x64: {name}"
            optional_size, flags = struct.unpack_from("<HH", data, pe+20)
            assert bool(flags & 0x2000) == name.endswith(".dll"), name
            optional = pe+24
            assert struct.unpack_from("<H", data, optional)[0] == 0x20B, name
            sections = []
            for i in range(count):
                offset = optional+optional_size+i*40
                virtual_size, rva, size, raw = struct.unpack_from("<IIII", data, offset+8)
                sections.append((rva, max(size, virtual_size), raw, size))

            def file_offset(rva, length=1):
                for start, span, raw, size in sections:
                    if start <= rva and rva+length <= start+span:
                        assert rva-start+length <= size, "RVA outside file-backed section"
                        result = raw+rva-start
                        assert result+length <= len(data), "truncated PE"
                        return result
                raise AssertionError(f"unmapped RVA {rva:#x} in {name}")

            imports = []
            import_rva, import_size = struct.unpack_from("<II", data, optional+120)
            if import_rva:
                for index in range(import_size//20):
                    descriptor = file_offset(import_rva+index*20, 20)
                    words = struct.unpack_from("<IIIII", data, descriptor)
                    if not any(words):
                        break
                    offset = file_offset(words[3])
                    end = data.index(b"\0", offset, min(len(data), offset+512))
                    imports.append(data[offset:end].decode("ascii"))
            assert not any("ffi" in imp.lower() for imp in imports), "libffi must be statically linked"
            item["imports"] = imports
            if name.endswith(".dll"):
                export_rva = struct.unpack_from("<I", data, optional+112)[0]
                directory = file_offset(export_rva, 40)
                name_count = struct.unpack_from("<I", data, directory+24)[0]
                names_rva = struct.unpack_from("<I", data, directory+32)[0]
                names = file_offset(names_rva, name_count*4)
                exports = []
                for i in range(name_count):
                    offset = file_offset(struct.unpack_from("<I", data, names+i*4)[0])
                    end = data.index(b"\0", offset, min(len(data), offset+512))
                    exports.append(data[offset:end].decode("ascii"))
                expected = {"cer_injected_host": {"cer_injected_start"}, "ordinary": {"add", "answer", "mixed", "buffers", "utf8_length", "utf16_length"},
                            "dependency": {"adjacent_value"}, "dependent": {"with_dependency"},
                            "aa_fixture": {"AaStopA", "AaStopB", "AaValue", "AaObserved", "AaWorkerA", "AaWorkerB", "AaBarrier", "AaIncrement"}}
                required_exports = expected.get(Path(name).stem, {"ce_script_abi_version", "ce_script_main"})
                assert required_exports <= set(exports), f"missing C exports in {name}"
                item["exports"] = exports
        files[name] = item
    print(json.dumps({"verified": True, "verification": "static package contents and PE imports only",
                      "runtime_executed": False, "files": files}, ensure_ascii=False))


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
    manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8-sig"))
    for field, variable in (("source_revision", "GITHUB_SHA"),
                            ("run_id", "GITHUB_RUN_ID"), ("run_attempt", "GITHUB_RUN_ATTEMPT")):
        if os.environ.get(variable):
            assert manifest[field] == os.environ[variable], (field, manifest[field], os.environ[variable])
    with tempfile.TemporaryDirectory(prefix="cer package with spaces ") as temporary:
        root = Path(temporary)
        archive = root / "portable.zip"
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as output:
            for source in package.rglob("*"):
                if source.is_file():
                    output.write(source, source.relative_to(package))
        with zipfile.ZipFile(archive) as source:
            source.extractall(root)
        exe = root / "cer.exe"

        def run(*args, stdin=None, check=True, env=None):
            result = subprocess.run([str(exe), *map(str, args)], input=stdin, cwd=root, env=env, capture_output=True, text=True, encoding="utf-8", timeout=30)
            if check:
                assert result.returncode == 0, (args, result.stdout, result.stderr)
            return result

        assert json.loads(run("--json", "runtime").stdout)["lua_version"] == "5.3"
        dll_dir = root / "DLL examples 中文"
        shutil.copytree(package / "examples/dll/bin", dll_dir)
        prototype = root / "add.json"
        shutil.copy2(package / "examples/dll/specs/add.json", prototype)
        no_compiler = os.environ.copy()
        no_compiler["CER_PHASE71_EXAMPLES"] = str(root / "examples/aa/phase7/v0.7.1")
        no_compiler["PATH"] = str(Path(os.environ["SystemRoot"]) / "System32")
        no_compiler["ProgramFiles(x86)"] = str(root / "no compiler")
        for key in ("VCINSTALLDIR", "INCLUDE", "LIB"):
            no_compiler.pop(key, None)
        assert all(shutil.which(name, path=no_compiler["PATH"]) is None
                   for name in ("cl.exe", "clang.exe", "clang++.exe", "g++.exe"))
        empty_spec = root / "empty.json"
        empty_spec.write_text(json.dumps({"version": 1, "return_type": "i32", "args": []}), encoding="utf-8")
        for version in ("5.3", "5.4"):
            for mode in ("isolated", "inproc"):
                called = run("--lua-version", version, "--json", "dll", "call", dll_dir / "ordinary.dll",
                             "--entry", "add", "--spec", prototype, "--mode", mode, env=no_compiler)
                result = json.loads(called.stdout)
                assert result["result"]["invocation"]["return_value"] == {"type": "i32", "value": "42"}
                adjacent = run("--lua-version", version, "--json", "dll", "call", dll_dir / "dependent.dll",
                               "--entry", "with_dependency", "--spec", empty_spec, "--mode", mode, env=no_compiler)
                assert json.loads(adjacent.stdout)["result"]["invocation"]["return_value"] == {"type": "i32", "value": "73"}
        target = subprocess.Popen([str(root / "cer-test-target.exe"), "--aa-fixture"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            info = json.loads(target.stdout.readline())
            for version in ("5.3", "5.4"):
                runtime = json.loads(run("--lua-version", version, "--json", "runtime").stdout)
                assert runtime["lua_version"] == version
                assert runtime["tool_version"] == manifest["version"]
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
            # All CER ABIs use the packaged DLL/host and compiler-free child
            # environment. Each invocation increments the fixture value once.
            for version in ("5.3", "5.4"):
                for mode in ("isolated", "inproc", "injected"):
                    for abi in (1, 2, 3):
                        library = (dll_dir / f"cer-v{abi}.dll").as_posix()
                        commands = (f"symbol fixture_value 0x{info['value']:x}\n"
                                    f'dll run "{library}" --mode {mode}\nwait\nquit\n')
                        called = run("--lua-version", version, "--pid", info["pid"], "--json",
                                     stdin=commands, env=no_compiler)
                        records = [json.loads(line) for line in called.stdout.splitlines() if line.strip()]
                        results = [record["result"]["invocation"] for record in records
                                   if "invocation" in record.get("result", {})]
                        assert len(results) == 1 and results[0]["return_code"] == 0, records
            target.stdin.write("get\n")
            target.stdin.flush()
            assert json.loads(target.stdout.readline())["value"] == 123474
            # Both packaged Lua runtimes assemble, execute the fixture's patched code,
            # restore it, and clean up without discovering a compiler or external assembler.
            aa_script = root / "中文 patch.cea"
            aa_script.write_text(f"[ENABLE]\n{info['code']:X}:\nmov eax,#42\n[DISABLE]\n{info['code']:X}:\ndb B8 07 00 00 00\n", encoding="utf-8")
            for version in ("5.3", "5.4"):
                child = subprocess.Popen([str(exe), "--lua-version", version, "--pid", str(info['pid']), "--json"], cwd=root, env=no_compiler, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8")
                try:
                    child.stdin.write(f'aa enable "{aa_script.as_posix()}"\n'); child.stdin.flush()
                    enabled = json.loads(child.stdout.readline())
                    assert "activation" in enabled, enabled
                    target.stdin.write("execute\n"); target.stdin.flush()
                    assert json.loads(target.stdout.readline())["return"] == 42
                    child.stdin.write("quit\n"); child.stdin.flush()
                    out, err = child.communicate(timeout=20)
                    assert child.returncode == 0, (out, err)
                    target.stdin.write("execute\n"); target.stdin.flush()
                    assert json.loads(target.stdout.readline())["return"] == 7
                finally:
                    if child.poll() is None: child.kill()
                    child.wait()
            # Execute the shipped nested include example from another working directory.
            phase7_source = root / "examples/aa/phase7/reassemble.cea"
            phase7_cwd = root / "another working directory"
            phase7_cwd.mkdir()
            for version in ("5.3", "5.4"):
                child = subprocess.Popen([str(exe), "--lua-version", version, "--pid", str(info['pid']), "--json"], cwd=phase7_cwd, env=no_compiler, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8")
                try:
                    def command(text):
                        child.stdin.write(text + "\n"); child.stdin.flush()
                        return json.loads(child.stdout.readline())
                    command(f"symbol fixture_code 0x{info['code']:X}")
                    assert command(f'aa check "{phase7_source.as_posix()}"')["valid"]
                    assert command("aa globals") == []
                    enabled = command(f'aa enable "{phase7_source.as_posix()}"')
                    target.stdin.write("execute\n"); target.stdin.flush()
                    assert json.loads(target.stdout.readline())["return"] == 42
                    globals_before = command("aa globals")
                    assert len(globals_before) == 1 and globals_before[0]["registered"]
                    command(f"aa disable {enabled['activation']['id']}")
                    assert command("aa globals")[0]["address"] == globals_before[0]["address"]
                    assert command("aa globals clear") == []
                    extensions = root / "examples/aa/phase7/v0.7.1"
                    assert command(f'aa check "{(extensions / "data.cea").as_posix()}"')["valid"]
                    assert command(f'lua "{(extensions / "data.lua").as_posix()}"')["running"]
                    finished = command("wait")
                    assert finished.get("result", {}).get("completed"), finished
                    assert command("aa globals clear") == []
                    loaded = command(f'aa check "{(extensions / "native.cea").as_posix()}"')
                    assert loaded["valid"] and len(loaded["library_executions"]) == 1
                    assert loaded["library_executions"][0]["library"]["base"] > 0xFFFFFFFF
                    enabled = command(f'aa enable "{(extensions / "native.cea").as_posix()}"')
                    executions = command("aa executions")
                    worker = next(e for e in executions if e["kind"] == "create_thread")
                    assert command(f"aa disable {enabled['activation']['id']}")["disabled"]
                    assert command(f"aa wait {worker['id']} --timeout-ms 1000")["state"] == "completed"
                    assert len(command("aa libraries")) == 1
                    assert command(f'lua "{(extensions / "native.lua").as_posix()}"')["running"]
                    finished = command("wait")
                    assert finished.get("result", {}).get("completed"), finished
                    assert "error" not in command(f'table load "{(extensions / "compatibility.ct").as_posix()}"')
                    for record in (1, 2):
                        assert "error" not in command(f"table activate {record}")
                        assert "error" not in command(f"table deactivate {record}")
                    child.stdin.write("quit\n"); child.stdin.flush()
                    out, err = child.communicate(timeout=20)
                    assert child.returncode == 0, (out, err)
                    target.stdin.write("execute\n"); target.stdin.flush()
                    assert json.loads(target.stdout.readline())["return"] == 7
                finally:
                    if child.poll() is None: child.kill()
                    child.wait()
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
                aa_source = directory / "cancel.cea"
                aa_source.write_text(f'globalalloc(shared_code,256,{info["code"]:X})\n[ENABLE]\nlabel(body)\nshared_code:\ndb 90\nalign 10 CC\nbody:\nreassemble({info["code"]:X})\nadd eax,#35\nret\n{info["code"]:X}:\njmp body\n[DISABLE]\n', encoding="utf-8")
                helper = subprocess.run([sys.executable, str(Path(__file__).resolve()), "--aa-ctrlc-worker", str(exe), str(info["pid"]), str(directory), version, str(aa_source)], creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=startup, capture_output=True, text=True, timeout=45, env=no_compiler)
                assert helper.returncode == 0, (helper.stdout, helper.stderr)
                assert json.loads((directory / "aa-ctrlc.json").read_text())["verified"]
                target.stdin.write("execute\n"); target.stdin.flush()
                assert json.loads(target.stdout.readline())["return"] == 7
                native_source = root / "examples/aa/phase7/v0.7.1/native.cea"
                helper = subprocess.run([sys.executable, str(Path(__file__).resolve()), "--aa-ctrlc-worker", str(exe), str(info["pid"]), str(directory), version, str(native_source)], creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=startup, capture_output=True, text=True, timeout=45, env=no_compiler)
                assert helper.returncode == 0, (helper.stdout, helper.stderr)
                assert json.loads((directory / "aa-ctrlc.json").read_text())["verified"]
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
    print(json.dumps({"verified": True, "source_revision": os.environ.get("GITHUB_SHA"), "run_id": os.environ.get("GITHUB_RUN_ID"), "lua_versions": ["5.3", "5.4"], "spaces": True, "stdio_cwd_exit": True, "ctrl_c": True, "missing_and_mismatched_companions": True, "precompiled_dll_without_compiler": True, "aa_without_compiler": True, "phase7_nested_include": True, "phase7_globals_clear": True, "phase7_ctrl_c": True, "phase71_scripts_and_native_threads": True, "phase71_native_ctrl_c": True, "version": manifest["version"], "run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"), "extracted_archive_different_cwd": True, "cer_abis": [1, 2, 3], "dll_modes": ["isolated", "inproc", "injected"], "adjacent_dll_dependency": True}))


def aa_ctrlc_worker(exe, pid, directory, version, source):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    assert kernel.SetConsoleCtrlHandler(None, False)
    child = subprocess.Popen([exe, "--lua-version", version, "--pid", pid, "--json", "aa", "run", source], cwd=directory, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        ready = queue.Queue()
        threading.Thread(target=lambda: ready.put(child.stderr.readline()), daemon=True).start()
        assert "enabled; press Ctrl+C" in ready.get(timeout=20)
        assert kernel.SetConsoleCtrlHandler(None, True)
        assert kernel.GenerateConsoleCtrlEvent(0, 0)
        out, err = child.communicate(timeout=15)
        assert child.returncode == 0 and json.loads(out)["disabled"], (child.returncode, out, err)
        Path(directory, "aa-ctrlc.json").write_text(json.dumps({"verified": True, "exit_code": child.returncode}), encoding="utf-8")
    finally:
        if child.poll() is None:
            subprocess.run(["taskkill", "/PID", str(child.pid), "/T", "/F"], capture_output=True, check=False)
        child.wait()


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--ctrlc-worker":
        ctrlc_worker(*sys.argv[2:])
    elif len(sys.argv) > 1 and sys.argv[1] == "--aa-ctrlc-worker":
        aa_ctrlc_worker(*sys.argv[2:])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("package", nargs="?", default="target/dist/cer")
        parser.add_argument("--static-only", action="store_true", help="inspect contents and PE imports; do not execute binaries")
        args = parser.parse_args()
        if args.static_only:
            verify_static(args.package)
        else:
            main(args.package)
