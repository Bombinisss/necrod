"""Exercise a release executable with an isolated, loopback-only world."""

import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import sys
import tempfile


def check(bin_dir, assets):
    executable = bin_dir.resolve() / ("necrod.exe" if os.name == "nt" else "necrod")
    media = assets.resolve(strict=True)
    if not (media / "maps" / "Muldraugh, KY").is_dir():
        raise ValueError(f"Missing map under {media}")
    env = {k: v for k, v in os.environ.items() if not k.startswith("NECROD_")}
    with tempfile.TemporaryDirectory(prefix="necrod-smoke-") as folder:
        save = Path(folder) / "save.db"
        env.update(NECROD_MEDIA=str(media), NECROD_SAVE=str(save))
        (save.parent / "ServerOptions.ini").write_text(
            "Open=false\nPublic=false\nMaxPlayers=8\nPVP=false\n", encoding="utf-8"
        )
        for verb in ("adduser", "setpassword"):
            result = subprocess.run(
                [str(executable), "127.0.0.1:0"],
                input=f"{verb} smoketest {secrets.token_hex(12)}\nsave\nquit\n",
                capture_output=True,
                cwd=folder,
                env=env,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=180,
            )
            required = ("game data from", "listening on 127.0.0.1", "Account updated.",
                        "console: World saved", "console: Quit")
            if result.returncode or not all(s in result.stderr for s in required):
                raise RuntimeError(result.stderr[-4000:])
            if not save.is_file() or save.stat().st_size == 0:
                raise RuntimeError("Missing world database")
            db = sqlite3.connect(save.as_uri() + "?mode=ro", uri=True)
            try:
                if db.execute("PRAGMA quick_check").fetchall() != [("ok",)]:
                    raise RuntimeError("SQLite quick_check failed")
            finally:
                db.close()
            print(f"{verb}, save, quit and SQLite quick_check passed")


if __name__ == "__main__":
    check(Path(sys.argv[1]), Path(sys.argv[2]))
