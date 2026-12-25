"""Offline tests for short-lived SITE replay tickets."""

import importlib.util
import json
import os
from pathlib import Path
import ssl
import stat
import tempfile
from threading import Event
import unittest
from unittest.mock import patch
from urllib.parse import urlunsplit

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("replay_site_session", ROOT / "scripts/replay/site_session.py")
site = importlib.util.module_from_spec(spec)
spec.loader.exec_module(site)


class SiteSessionTests(unittest.TestCase):
    def setUp(self):
        base = Path(os.environ.get("TMPDIR") or os.environ.get("TEMP") or "/tmp")
        if os.name == "nt" and (base.drive.upper() not in {"D:", "E:"} or base.resolve() != base):
            self.skipTest("configure a private non-system test directory")
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory(dir=base)))
        self.repo = self.temp / "checkout"
        self.repo.mkdir()
        self.access = self.temp / "login"
        self.access.write_bytes(b"opaque-first\n")
        self.access.chmod(0o600)
        self.origin = urlunsplit(("https", "issuer.invalid", "", "", ""))
        self.env = {
            "AIOS_REPLAY_ACCESS_TOKEN_FILE": str(self.access),
            "PLANT_SITE_TICKET_SECRET": "测" * 11,
            "AIOS_REPLAY_RS_SERVER": self.origin,
            "TMPDIR": str(self.temp),
        }
        self.connect = self.enterContext(patch.object(site, "HTTPSConnection"))
        self.connection = self.connect.return_value
        self.response = self.connection.getresponse.return_value
        self.response.status = 200
        self.response.read.return_value = self.reply("opaque-model")

    @staticmethod
    def reply(ticket, ttl=60):
        return json.dumps({"ticket": ticket, "expires_in": ttl}).encode()

    def session(self, **overrides):
        return site.SiteSession.from_env(self.env | overrides, self.repo)

    def assert_clean(self):
        self.assertEqual(set(self.temp.iterdir()), {self.access, self.repo})

    def test_configuration_is_offline_and_rejects_unsafe_origins_and_paths(self):
        self.session()
        for key in self.env:
            with self.subTest(key=key), self.assertRaises(site.SiteError):
                self.session(**{key: ""})
        for suffix in ("/", "/other", "?", "#", ":0", ":65536", ":", "\\other", "\n", "@other.invalid"):
            with self.subTest(suffix=suffix), self.assertRaises(site.SiteError):
                self.session(AIOS_REPLAY_RS_SERVER=self.origin + suffix)
        with self.assertRaises(site.SiteError):
            self.session(AIOS_REPLAY_RS_SERVER=self.origin.replace("https", "http"))
        with self.assertRaises(site.SiteError):
            self.session(PLANT_SITE_TICKET_SECRET="测" * 10)
        for path in (self.repo, self.repo / "login", "login", self.temp, self.temp / "missing"):
            with self.subTest(path=path), self.assertRaises(site.SiteError):
                self.session(AIOS_REPLAY_ACCESS_TOKEN_FILE=str(path))
        with self.assertRaises(site.SiteError):
            self.session(TMPDIR=str(self.repo))
        self.connect.assert_not_called()
        self.assert_clean()

    def test_shared_or_linked_login_is_rejected(self):
        alias = self.temp / "alias"
        alias.hardlink_to(self.access)
        with self.assertRaises(site.SiteError):
            self.session()
        alias.unlink()
        if os.name == "nt":
            with self.assertRaises(site.SiteError):
                self.session(AIOS_REPLAY_ACCESS_TOKEN_FILE=str(Path("C:/") / "login"))
        else:
            alias.symlink_to(self.access)
            with self.assertRaises(site.SiteError):
                self.session(AIOS_REPLAY_ACCESS_TOKEN_FILE=str(alias))
            self.access.chmod(0o640)
            with self.assertRaises(site.SiteError):
                self.session()
        self.connect.assert_not_called()

    def test_authenticated_post_private_ticket_and_cleanup_even_on_body_error(self):
        session = self.session()
        with self.assertRaisesRegex(RuntimeError, "interrupted"):
            with session:
                session.check()
                self.connect.assert_called_once()
                args, kwargs = self.connect.call_args
                self.assertEqual(args, ("issuer.invalid", 443))
                self.assertTrue(kwargs["context"].check_hostname)
                self.assertEqual(kwargs["context"].verify_mode, ssl.CERT_REQUIRED)
                self.assertIsNone(kwargs["context"].keylog_filename)
                self.assertGreater(kwargs["timeout"], 0)
                self.connection.request.assert_called_once_with(
                    "POST", "/auth/model-ticket", body=b"{}",
                    headers={"Authorization": "Bearer opaque-first", "Content-Type": "application/json"},
                )
                path = session.ticket_file
                self.assertEqual(path.parent.parent, self.temp)
                self.assertEqual(path.read_bytes(), b"opaque-model")
                self.assertEqual(list(path.parent.iterdir()), [path])
                if os.name != "nt":
                    for item in (path, path.parent):
                        self.assertEqual(stat.S_IMODE(item.stat().st_mode) & 0o077, 0)
                raise RuntimeError("interrupted")
        self.assert_clean()
        self.assertEqual(self.access.read_bytes(), b"opaque-first\n")

    def test_http_statuses_and_redirects_are_terminal_and_sanitized(self):
        for status in (401, 403, 404, 503, 302, 307, 500):
            self.connect.reset_mock()
            self.response.status = status
            with self.subTest(status=status), self.assertRaises(site.SiteError) as raised:
                with self.session():
                    self.fail("unexpected successful exchange")
            if status in (401, 403, 404, 503):
                self.assertIn(str(status), str(raised.exception))
            self.assertNotIn(self.origin, str(raised.exception))
            self.connection.request.assert_called_once()
            self.response.read.assert_not_called()
            self.assert_clean()

    def test_invalid_replies_and_transport_errors_do_not_leak_secrets(self):
        for reply in (b"{}", b"null", b"not json", self.reply(""), self.reply("a b"),
                      self.reply(2), self.reply("x" * 16385), b" " * 32769 + self.reply("x"),
                      *(self.reply("x", ttl) for ttl in (True, 0, 61, 1.5, "30"))):
            self.response.read.return_value = reply
            with self.assertRaises(site.SiteError):
                with self.session():
                    self.fail("invalid response accepted")
            self.assert_clean()
        self.response.read.side_effect = TimeoutError(self.origin + " opaque-first opaque-model")
        with self.assertRaises(site.SiteError) as raised:
            with self.session():
                self.fail("transport error ignored")
        for private in (self.origin, "opaque-first", "opaque-model", str(self.access)):
            self.assertNotIn(private, str(raised.exception))
        self.assertTrue(raised.exception.__suppress_context__)
        self.assert_clean()

    def test_invalid_login_does_not_reach_network(self):
        for value in (b"", b"first\nsecond", b"x\r\nInjected: header", b"\x00", b"x" * 16385):
            self.access.write_bytes(value)
            with self.assertRaises(site.SiteError):
                with self.session():
                    self.fail("malformed login accepted")
            self.assert_clean()
        self.connect.assert_not_called()

    def test_rotation_and_failed_renewal(self):
        # Advance the worker's scheduled waits on demand, without sleeping.
        waits, rotated, stopped = [], Event(), Event()
        access = self.access

        class Schedule(Event):
            def wait(self, timeout=None):
                waits.append(timeout)
                if len(waits) == 1:
                    access.write_bytes(b"opaque-next")
                    return False
                rotated.set()
                return super().wait(timeout)

        with patch.object(site, "Event", Schedule), patch.object(site, "monotonic", return_value=100):
            self.response.read.side_effect = [self.reply("old", 1), self.reply("new")]
            with self.session() as session:
                self.assertTrue(rotated.wait(5))
                session.check()
                self.assertEqual(session.ticket_file.read_bytes(), b"new")
                self.assertLess(waits[0], 1)
                self.assertGreater(waits[0], 0)
                self.assertEqual(self.connection.request.call_args.kwargs["headers"]["Authorization"],
                                 "Bearer opaque-next")
            self.assert_clean()

        class RejectAfterFirst(Event):
            def wait(self, timeout=None):
                return False

            def set(self):
                super().set()
                stopped.set()

        self.response.read.side_effect = [self.reply("temporary"), TimeoutError("private")]
        with patch.object(site, "Event", RejectAfterFirst), self.assertRaises(site.SiteError) as raised:
            with self.session() as session:
                self.assertTrue(stopped.wait(5))
                with self.assertRaises(site.SiteError):
                    session.check()
                self.assertFalse(session.ticket_file.exists())
        self.assertNotIn("private", str(raised.exception))
        self.assert_clean()

    def test_expired_ticket_is_invalidated(self):
        class Paused(Event):
            def wait(self, timeout=None):
                return super().wait()

        with patch.object(site, "Event", Paused), patch.object(site, "monotonic", return_value=100) as clock:
            with self.session() as session:
                clock.return_value = 161
                with self.assertRaises(site.SiteError):
                    session.check()
                self.assertFalse(session.ticket_file.exists())
        self.assert_clean()

    def test_cleanup_preserves_unrelated_files(self):
        with self.assertRaises(site.SiteError):
            with self.session() as session:
                other = session.ticket_file.parent / "unrelated"
                other.write_bytes(b"retained")
        self.assertEqual(other.read_bytes(), b"retained")
        self.assertFalse(session.ticket_file.exists())

    def test_failed_atomic_publication_removes_staged_ticket(self):
        with patch.object(Path, "replace", side_effect=PermissionError("opaque-model")), \
                self.assertRaises(site.SiteError) as raised:
            with self.session():
                self.fail("failed publication ignored")
        self.assertNotIn("opaque-model", str(raised.exception))
        self.assert_clean()
