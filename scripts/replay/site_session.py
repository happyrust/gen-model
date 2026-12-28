"""Exchange an existing rs-server login for short-lived AMS replay tickets."""

from __future__ import annotations

import json
import os
import re
import ssl
import stat
import tempfile
from collections.abc import Mapping
from http.client import HTTPSConnection
from pathlib import Path
from threading import Event, Lock, Thread
from time import monotonic
from urllib.parse import urlsplit

_LIMIT = 16384
_STATUS = {
    401: "401 login expired or rejected",
    403: "403 login cannot issue model tickets",
    404: "404 model ticket route unavailable",
    503: "503 ticket issuer unavailable or unconfigured",
}


class SiteError(Exception):
    """A diagnostic safe for replay logs."""


def _origin(value: str) -> tuple[str, int]:
    try:
        parsed = urlsplit(value)
        host, port = parsed.hostname, parsed.port
        if (parsed.scheme == "https" and host and port != 0
                and re.fullmatch(r"https://(?:\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::[0-9]{1,5})?",
                                 value, re.ASCII | re.IGNORECASE)
                and (":" in host or all(re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", part)
                                        for part in host.split(".")))):
            return host, port or 443
    except ValueError:
        pass
    raise SiteError("AIOS_REPLAY_RS_SERVER must be an HTTPS origin without a path")


def _external(path: Path, repo: Path) -> os.stat_result:
    if not path.is_absolute() or ".." in path.parts or path.is_relative_to(repo):
        raise SiteError("SITE paths must be absolute and outside the checkout")
    if os.name == "nt" and (not re.fullmatch(r"[D-Zd-z]:", path.drive) or ":" in str(path)[2:]):
        raise SiteError("SITE paths require a non-system local volume")
    for part in (*reversed(path.parents), path):
        info = part.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise SiteError("Linked SITE paths are forbidden")
    if path.resolve(strict=True) != path:
        raise SiteError("SITE paths must use their physical locations")
    return info


def _private(path: Path, info: os.stat_result) -> None:
    if os.name != "nt":
        if info.st_uid != os.geteuid() or info.st_mode & 0o077:
            raise SiteError("SITE credentials must be owner-only")
        return

    # Inspect the actual owner and DACL, including inherited grants. Windows
    # chmod cannot restrict access. Only accept ordinary allow ACEs for the
    # current user, owner rights, SYSTEM and local administrators.
    import ctypes as c

    api = c.windll.advapi32
    size = c.c_uint32()
    user = c.create_string_buffer(512)
    descriptor = c.create_string_buffer(65536)
    sid, sddl = c.c_wchar_p(), c.c_wchar_p()
    try:
        # Current process token, TokenUser, OWNER | DACL security information.
        if not (api.GetTokenInformation(c.c_void_p(-4), 1, user, len(user), c.byref(size))
                and api.ConvertSidToStringSidW(c.c_void_p.from_buffer(user), c.byref(sid))
                and api.GetFileSecurityW(str(path), 5, descriptor, len(descriptor), c.byref(size))
                and api.ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor, 1, 5, c.byref(sddl), None)):
            raise SiteError("Cannot verify Windows SITE permissions")
        allowed = rf"(?:{re.escape(sid.value)}|SY|BA)"
        if not re.fullmatch(rf"O:{allowed}D:[PAI]*(?:\(A;[A-Z]*;[A-Za-z0-9]+;;;(?:{allowed}|OW)\))+",
                            sddl.value):
            raise SiteError("Windows SITE permissions are too broad or unsupported")
    finally:
        for allocated in (sid, sddl):
            if allocated:
                c.windll.kernel32.LocalFree(allocated)


def _access_file(path: Path, repo: Path) -> os.stat_result:
    info = _external(path, repo)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= _LIMIT:
        raise SiteError("AIOS_REPLAY_ACCESS_TOKEN_FILE must be a single private login file")
    _private(path, info)
    return info


def _login(path: Path, repo: Path) -> str:
    try:
        expected = _access_file(path, repo)
        with path.open("rb") as stream:
            opened = os.fstat(stream.fileno())
            if not os.path.samestat(opened, expected) or opened.st_nlink != 1:
                raise SiteError("SITE login file changed during open")
            raw = stream.read(_LIMIT + 1)
        if len(raw) <= _LIMIT and re.fullmatch(rb"[!-~]+(?:\r?\n)?", raw):
            return raw.rstrip().decode("ascii")
    except OSError:
        pass
    raise SiteError("Cannot read a single login from AIOS_REPLAY_ACCESS_TOKEN_FILE")


def _exchange(origin: tuple[str, int], login: str) -> tuple[bytes, int]:
    try:
        # create_default_context would honor an inherited SSLKEYLOGFILE.
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_default_certs()
        connection = HTTPSConnection(*origin, timeout=5, context=context)
        try:
            connection.request("POST", "/auth/model-ticket", body=b"{}", headers={
                "Authorization": "Bearer " + login, "Content-Type": "application/json",
            })
            response = connection.getresponse()
            if response.status != 200:
                reason = _STATUS.get(response.status, "unexpected HTTP status")
                if 300 <= response.status < 400:
                    reason = "redirect refused"
                raise SiteError("SITE ticket exchange failed (" + reason + ")")
            raw = response.read(_LIMIT * 2 + 1)
        finally:
            connection.close()
    except SiteError:
        raise
    except Exception:
        raise SiteError("SITE ticket exchange transport failed") from None

    try:
        if len(raw) <= _LIMIT * 2:
            data = json.loads(raw.decode("utf-8"))
            ticket, ttl = data["ticket"], data["expires_in"]
            if (isinstance(ticket, str) and len(ticket) <= _LIMIT and re.fullmatch(r"[!-~]+", ticket)
                    and type(ttl) is int and 1 <= ttl <= 60):
                return ticket.encode("ascii"), ttl
    except (ValueError, TypeError, KeyError, RecursionError):
        pass
    raise SiteError("Invalid SITE ticket response")


class SiteSession:
    """One private ticket directory and one renewal worker per replay run."""

    ticket_file: Path

    @classmethod
    def from_env(cls, env: Mapping[str, str], repo: Path) -> SiteSession:
        try:
            if len(env.get("PLANT_SITE_TICKET_SECRET", "").strip().encode("utf-8")) < 32:
                raise SiteError("PLANT_SITE_TICKET_SECRET requires at least 32 UTF-8 bytes")
            origin = _origin(env.get("AIOS_REPLAY_RS_SERVER", ""))
            repo = repo.resolve(strict=True)
            if not env.get("AIOS_REPLAY_ACCESS_TOKEN_FILE"):
                raise SiteError("AIOS_REPLAY_ACCESS_TOKEN_FILE is required")
            access = Path(env["AIOS_REPLAY_ACCESS_TOKEN_FILE"])
            _access_file(access, repo)
            temp = Path(env.get("TMPDIR") or env.get("TEMP") or env.get("TMP") or "")
            if not stat.S_ISDIR(_external(temp, repo).st_mode):
                raise SiteError("SITE requires a configured temporary directory")
            return cls(origin, access, repo, temp)
        except (OSError, ValueError, RuntimeError):
            raise SiteError("Cannot verify SITE login file or temporary directory") from None

    def __init__(self, origin: tuple[str, int], access: Path, repo: Path, temp: Path):
        self._origin, self._access, self._repo, self._temp = origin, access, repo, temp
        self._stop = Event()
        self._lock = Lock()
        self._worker = Thread(target=self._renew, name="site-ticket")
        self._failure: str | None = None
        self._published: os.stat_result | None = None
        self._expires = 0.0

    def __enter__(self) -> SiteSession:
        if hasattr(self, "ticket_file"):
            raise SiteError("SITE session already used")
        try:
            _external(self._temp, self._repo)
            directory = Path(tempfile.mkdtemp(prefix="site-", dir=self._temp))
            self.ticket_file = directory / "model.ticket"
            # mkdtemp requests 0700. Verify the resulting DACL before use,
            # including on Python builds and volumes that ignore this mode.
            self._directory = _external(directory, self._repo)
            _private(directory, self._directory)
            self._refresh()
            self._worker.start()
            return self
        except BaseException as error:
            if hasattr(self, "ticket_file"):
                self.__exit__(type(error), error, None)
            if isinstance(error, SiteError) or not isinstance(error, Exception):
                raise
            raise SiteError("Cannot start private SITE session") from None

    def _owns_ticket(self) -> bool:
        current = _external(self.ticket_file.parent, self._repo)
        if not os.path.samestat(self._directory, current):
            raise SiteError("SITE directory changed outside this session")
        try:
            actual = self.ticket_file.lstat()
        except FileNotFoundError:
            return False
        if self._published is None or not os.path.samestat(actual, self._published):
            raise SiteError("SITE ticket replaced outside this session")
        return True

    def _refresh(self) -> None:
        login = _login(self._access, self._repo)
        started = monotonic()
        ticket, ttl = _exchange(self._origin, login)
        expires = started + ttl
        with self._lock:
            if self._stop.is_set():
                return
            self._owns_ticket()
            pending = tempfile.NamedTemporaryFile(dir=self.ticket_file.parent, delete=False)
            stage = Path(pending.name)
            try:
                with pending as stream:
                    _private(stage, stage.lstat())
                    stream.write(ticket)
                if monotonic() >= expires:
                    raise SiteError("SITE ticket expired before publication")
                published = stage.lstat()
                stage.replace(self.ticket_file)
                self._published, self._expires = published, expires
            except BaseException:
                stage.unlink(missing_ok=True)
                raise

    def _invalidate(self) -> None:
        self._stop.set()
        if self._published is not None and self._owns_ticket():
            self.ticket_file.unlink()
        self._published = None

    def _renew(self) -> None:
        try:
            while not self._stop.wait(max(0.0, (self._expires - monotonic()) * 0.7)):
                self._refresh()
        except Exception as error:
            with self._lock:
                self._failure = str(error) if isinstance(error, SiteError) else "SITE ticket renewal failed"
                try:
                    self._invalidate()
                except (OSError, SiteError):
                    self._failure = "SITE ticket renewal and cleanup failed"

    def check(self) -> None:
        with self._lock:
            if self._failure:
                raise SiteError(self._failure)
            if self._stop.is_set() or monotonic() >= self._expires:
                try:
                    self._invalidate()
                except OSError:
                    raise SiteError("Cannot invalidate expired SITE ticket") from None
                raise SiteError("SITE session expired or inactive")

    def __exit__(self, exc_type, exc, tb) -> None:
        self._stop.set()
        if self._worker.ident is not None:
            self._worker.join()
        try:
            self._invalidate()
            self.ticket_file.parent.rmdir()
        except OSError:
            raise SiteError("Cannot clean up private SITE directory") from None
        if exc_type is None and self._failure:
            raise SiteError(self._failure)
