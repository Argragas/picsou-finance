"""The shared Camoufox launcher: same browser settings as Camoufox's own, without its memory."""

import asyncio
import json
import subprocess
import sys
import unittest
from unittest.mock import AsyncMock, MagicMock, patch

from picsou_sidecar import camoufox as launcher

# What the sidecars pass, a proxy included.
SETTINGS = {
    "headless": True, "humanize": 1.5, "os": "linux", "locale": "fr-FR", "block_webrtc": True,
    "proxy": {"server": "http://proxy.invalid:3128"},
}


class CamoufoxLaunchTest(unittest.TestCase):
    def test_the_settings_survive_the_other_process(self):
        # In a process of its own: camoufox must not be loaded by the test run's.
        direct = json.loads(subprocess.run(
            [sys.executable, "-c", "import json\nfrom camoufox.utils import launch_options\n"
             f"print(json.dumps(launch_options(**{SETTINGS!r})))"],
            capture_output=True, text=True, check=True).stdout)
        options = asyncio.run(launcher._launch_options(SETTINGS))

        # The fingerprint (in `env`) is drawn at random each time, WebGL 2 with it.
        for drawn in (options, direct):
            drawn["firefox_user_prefs"].pop("webgl.enable-webgl2")
        self.assertEqual({k: v for k, v in options.items() if k != "env"}, {k: v for k, v in direct.items() if k != "env"})
        self.assertEqual(options["proxy"], SETTINGS["proxy"])
        self.assertIs(options["headless"], True)
        self.assertIs(options["firefox_user_prefs"]["media.peerconnection.enabled"], False)
        config = json.loads("".join(
            options["env"][name] for name in sorted(
                (n for n in options["env"] if n.startswith("CAMOU_CONFIG_")), key=lambda n: int(n.rsplit("_", 1)[1]))))
        self.assertIn("Linux", config["navigator.userAgent"])
        self.assertEqual(config["humanize:maxTime"], 1.5)

    def test_a_launch_does_not_load_camoufox_in_the_sidecar(self):
        check = (
            "import asyncio, sys\n"
            "from picsou_sidecar.camoufox import AsyncCamoufox, _launch_options\n"
            f"asyncio.run(_launch_options({SETTINGS!r}))\n"
            "print(sorted({'camoufox', 'browserforge', 'numpy'} & set(sys.modules)))\n"
        )
        done = subprocess.run([sys.executable, "-c", check], capture_output=True, text=True, check=True)
        self.assertEqual(done.stdout.strip(), "[]")

    def test_refused_settings_raise_instead_of_launching_a_plain_firefox(self):
        with self.assertRaisesRegex(RuntimeError, "launch settings"):
            asyncio.run(launcher._launch_options({"os": "not-a-system"}))

    def test_a_cancelled_launch_leaves_no_process_behind(self):
        process = MagicMock(returncode=None, communicate=AsyncMock(side_effect=asyncio.CancelledError))
        with patch.object(launcher.asyncio, "create_subprocess_exec", AsyncMock(return_value=process)), \
                self.assertRaises(asyncio.CancelledError):
            asyncio.run(launcher._launch_options(SETTINGS))
        process.kill.assert_called_once_with()


if __name__ == "__main__":
    unittest.main()
