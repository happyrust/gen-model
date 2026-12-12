"""Route maturin's native cargo lookup through Forge; certify the wheel from this invocation."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

TOOLCHAIN = "nightly-2026-11-13"


def main(argv):
    if os.environ.get("FORGE_NO_LLVM_FALLBACK") != "1":
        raise SystemExit("maturin requires strict Forge setup")
    if argv.count("--out") != 1 or argv[:1] != ["build"]:
        raise SystemExit("expected maturin build ... --out DIRECTORY")
    i = argv.index("--out") + 1
    dest = Path(argv[i]).resolve()
    exe = ".exe" if os.name == "nt" else ""
    forge = Path(os.environ["FORGE_HOME"]) / "bin" / ("forge" + exe)
    if shutil.which("rustup"):
        real = {n: subprocess.check_output(["rustup", "which", "--toolchain", TOOLCHAIN, n],
                                           text=True).strip() for n in ("cargo", "rustc")}
    else:
        real = {n: os.environ["FORGE_" + n.upper()] for n in ("cargo", "rustc")}
    revision = subprocess.check_output([real["rustc"], "-vV"], text=True).splitlines()
    if "commit-hash: 8eb778d04094d3af4b26580cab327e0413eb1e02" not in revision:
        raise SystemExit("Wheel requires the exact nightly-2026-11-13 rustc plugin ABI")
    with tempfile.TemporaryDirectory(dir=os.environ.get("RUNNER_TEMP")) as td:
        t = Path(td)
        (t / "Cargo.toml").write_text(
            '[package]\nname="forge-wheel-router"\nversion="0.0.0"\nedition="2021"\n'
            '[[bin]]\nname="forge-wheel-router"\npath="main.rs"\n[workspace]\n', encoding="ascii")
        shutil.copyfile(Path(__file__).with_name("wheel_router.rs"), t / "main.rs")
        router_env = {**os.environ, "RUSTUP_TOOLCHAIN": TOOLCHAIN, "FORGE_CARGO": real["cargo"],
                      "FORGE_RUSTC": real["rustc"], "CARGO_TARGET_DIR": str(t / "target")}
        subprocess.run([str(forge), "+" + TOOLCHAIN, "build", "--offline"], cwd=t,
                       env=router_env, check=True)
        shim = t / "shim"
        shim.mkdir()
        cargo = shim / ("cargo" + exe)
        shutil.copy2(t / "target" / "debug" / ("forge-wheel-router" + exe), cargo)
        log = t / "rust-compiles"
        out = t / "wheel"
        out.mkdir()
        # Do not override project RUSTFLAGS, FEATURES or CARGO_TARGET_DIR.
        child = {**os.environ, "PATH": str(shim) + os.pathsep + os.environ["PATH"],
                 "CARGO": str(cargo), "RUSTUP_TOOLCHAIN": TOOLCHAIN, "FORGE_CARGO": real["cargo"],
                 "FORGE_RUSTC": real["rustc"], "GENMODEL_FORGE_BIN": str(forge),
                 "GENMODEL_FORGE_WHEEL_LOG": str(log)}
        args = list(argv)
        args[i] = str(out)
        subprocess.run(["maturin", *args], check=True, env=child)
        wheels = list(out.glob("*.whl"))
        if len(wheels) != 1 or not log.is_file() or not set(log.read_text(encoding="utf-8").splitlines()) & {"build", "rustc"}:
            raise RuntimeError("No unique fresh wheel with a successful Forge cargo build/rustc invocation")
        dest.mkdir(parents=True, exist_ok=True)
        built = dest / wheels[0].name
        shutil.copy2(wheels[0], built)
        if os.environ.get("GITHUB_ENV"):
            with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as f:
                print("GENMODEL_FRESH_WHEEL=" + str(built), file=f)
        print("Fresh Forge wheel:", built)


if __name__ == "__main__":
    main(sys.argv[1:])
