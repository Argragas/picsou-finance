"""Camoufox without its Python side staying in memory. Only the `camoufox` base image can import this."""

import asyncio
import json
import sys
from typing import Any

from playwright.async_api import Browser, PlaywrightContextManager

# Importing camoufox loads fingerprint data worth about 60 MiB, which Python never gives back. It is
# only needed to compute the launch settings, so a process that ends right after does it.
# stdout carries the answer alone: whatever camoufox prints goes to stderr. A failure names only its
# type: this process does not go through SafeFormatter, and the settings can hold a proxy password.
_COMPUTE_OPTIONS = """
import contextlib, json, sys
try:
    with contextlib.redirect_stdout(sys.stderr):
        from camoufox.utils import launch_options
        options = launch_options(**json.load(sys.stdin))
except Exception as error:
    sys.exit(f"Camoufox launch settings: {type(error).__name__}")
json.dump(options, sys.stdout)
"""


async def _launch_options(settings: dict[str, Any]) -> dict[str, Any]:
    process = await asyncio.create_subprocess_exec(
        sys.executable, "-c", _COMPUTE_OPTIONS,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
    )
    try:
        answer, _ = await process.communicate(json.dumps(settings).encode())
    except BaseException:
        if process.returncode is None:
            process.kill()
        raise
    if process.returncode:
        raise RuntimeError(f"Camoufox launch settings failed (exit code {process.returncode})")
    return json.loads(answer)


class AsyncCamoufox(PlaywrightContextManager):
    """`camoufox.async_api.AsyncCamoufox`, for settings that JSON can carry."""

    def __init__(self, **settings: Any) -> None:
        super().__init__()
        self._settings = settings
        self._browser: Browser | None = None

    async def __aenter__(self) -> Browser:
        playwright = await super().__aenter__()
        self._browser = await playwright.firefox.launch(**await _launch_options(self._settings))
        return self._browser

    async def __aexit__(self, *args: Any) -> None:
        if self._browser:
            await self._browser.close()
        await super().__aexit__(*args)
