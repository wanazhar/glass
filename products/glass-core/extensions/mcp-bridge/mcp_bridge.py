#!/usr/bin/env python3
"""glass MCP bridge: make Model Context Protocol tools callable, out of process.

The core binary keeps its "no MCP" size argument — this bridge is an ordinary
glass extension. It reads `~/.config/glass-core/mcp.json` (or GC_MCP_CONFIG):

    {
      "servers": {
        "files": { "command": ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/tmp"] },
        "notes": { "command": ["python3", "/path/notes_server.py"], "env": { "NOTES_DIR": "~/notes" } },
        "remote": { "type": "streamable-http", "url": "https://mcp.example.com/mcp",
                    "headers": { "Authorization": "Bearer …" } }
      }
    }

Each server's tools are declared namespaced as `mcp__<server>__<tool>` with
their JSON Schema passed through. Beyond 40 tools the manifest switches to two
meta-tools, `mcp_search` and `mcp_call`, so a large server does not inflate
every prompt (the same "deferred tools" idea Claude Code's tool search uses).

Transports: stdio and Streamable HTTP. Version negotiation probes with
`server/discover` first (the stateless 2026-07-28 revision, where every
request carries `_meta` instead of a handshake) and falls back to the classic
`initialize` handshake for older servers, which remain the majority. The
legacy HTTP+SSE transport is deprecated in the spec and refused with a
pointer to `streamable-http`. A server that fails to start or dies is
reported on stderr and skipped; it never hangs a turn.
"""

import json
import base64
import re
import hashlib
import ipaddress
import os
import select
import shutil
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

PROTOCOL = 1
CLIENT_INFO = {"name": "glass-core", "version": "1.0"}
# The stateless revision (2026-07-28) replaced the initialize handshake with
# per-request _meta and a required server/discover; the classic handshake is
# kept for older servers, which remain the majority.
STATELESS_VERSION = "2026-07-28"
LEGACY_VERSION = "2024-11-05"
INIT_TIMEOUT = 8.0
CALL_TIMEOUT = 120.0
DEFER_AT = 40  # switch to search/call meta-tools above this many tools
MAX_HTTP_RESPONSE = 8 * 1024 * 1024
MAX_STDIO_MESSAGE = 8 * 1024 * 1024
# Agent Plugins 1.0 schema identifiers (agent-plugins.org).
PLUGIN_MCP_SCHEMA = "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json"
MAX_PLUGIN_LOCK_BYTES = 1024 * 1024
MAX_CONFIG_BYTES = 1024 * 1024


def plugin_content_hash(root):
    """Match Rust plugins::content_hash and reject all symlinks in the tree."""
    root = os.path.abspath(root)
    if os.path.islink(root):
        raise ValueError("plugin root is a symlink")
    root = os.path.realpath(root)
    files = []
    pending = [root]
    while pending:
        directory = pending.pop()
        with os.scandir(directory) as entries:
            for entry in entries:
                if entry.is_symlink():
                    raise ValueError(f"symlink is not allowed: {entry.path}")
                if entry.is_dir(follow_symlinks=False):
                    pending.append(entry.path)
                elif entry.is_file(follow_symlinks=False):
                    relative = os.path.relpath(entry.path, root).replace(os.sep, "/")
                    files.append((relative.encode("utf-8"), entry.path))
    files.sort(key=lambda item: item[0])
    hashed = hashlib.sha256()
    for path, filename in files:
        hashed.update(len(path).to_bytes(8, "little"))
        hashed.update(path)
        with open(filename, "rb") as stream:
            size = os.fstat(stream.fileno()).st_size
            hashed.update(size.to_bytes(8, "little"))
            remaining = size
            while remaining:
                chunk = stream.read(min(65536, remaining))
                if not chunk:
                    raise ValueError("plugin changed during hashing")
                hashed.update(chunk)
                remaining -= len(chunk)
            if stream.read(1):
                raise ValueError("plugin changed during hashing")
    return hashed.hexdigest()


def plugin_receipts(plugins):
    """Read managed receipts; malformed receipt state disables plugin MCP."""
    path = os.path.join(plugins, "lock.json")
    try:
        with open(path, "rb") as stream:
            raw = stream.read(MAX_PLUGIN_LOCK_BYTES + 1)
    except FileNotFoundError:
        return {}, False
    except OSError as error:
        print(f"mcp-bridge: cannot read plugin integrity receipts: {error}", file=sys.stderr)
        return {}, True
    if len(raw) > MAX_PLUGIN_LOCK_BYTES:
        print("mcp-bridge: plugin integrity receipts exceed size limit; plugin MCP disabled", file=sys.stderr)
        return {}, True
    try:
        lock = json.loads(raw)
        entries = lock.get("plugins", {}) if isinstance(lock, dict) else None
        if not isinstance(entries, dict):
            raise ValueError("plugins must be an object")
        for name, receipt in entries.items():
            if not isinstance(name, str) or not isinstance(receipt, dict):
                raise ValueError("invalid plugin receipt entry")
            source = receipt.get("source")
            if not isinstance(source, str) or not source or len(source.encode("utf-8")) > 16_384:
                raise ValueError(f"invalid source in plugin receipt for {name}")
            file_hash = receipt.get("hash")
            if not isinstance(file_hash, str) or len(file_hash) != 64 or any(c not in "0123456789abcdef" for c in file_hash):
                raise ValueError(f"invalid SHA256 receipt for {name}")
            version = receipt.get("version")
            if not isinstance(version, str) or not version or len(version) > 256:
                raise ValueError(f"invalid version in plugin receipt for {name}")
            revision = receipt.get("revision")
            if revision is not None and (
                not isinstance(revision, str)
                or len(revision) != 40
                or any(c not in "0123456789abcdefABCDEF" for c in revision)
            ):
                raise ValueError(f"invalid revision in plugin receipt for {name}")
            capabilities = receipt.get("capabilities")
            if not isinstance(capabilities, dict) or any(
                key not in {"filesystem", "network", "subprocess"} for key in capabilities
            ):
                raise ValueError(f"invalid capabilities in plugin receipt for {name}")
            if len(json.dumps(capabilities, separators=(",", ":")).encode("utf-8")) > 16_384:
                raise ValueError(f"capabilities exceed size limit for {name}")
        return entries, False
    except (ValueError, UnicodeDecodeError, TypeError) as error:
        print(f"mcp-bridge: invalid plugin integrity receipts: {error}; plugin MCP disabled", file=sys.stderr)
        return {}, True


def stateless_meta(version, elicitation=False):
    return {
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientCapabilities": (
            {"elicitation": {"form": {}, "url": {}}} if elicitation else {}
        ),
        "io.modelcontextprotocol/clientInfo": CLIENT_INFO,
    }


def config_dir():
    xdg = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    return os.path.join(xdg, "glass-core")


CONFIG_OVERRIDE = None
RESOLVED_SECRETS = []


def config_path():
    override = CONFIG_OVERRIDE or os.environ.get("GC_MCP_CONFIG")
    if override:
        return override
    return os.path.join(config_dir(), "mcp.json")


def read_config():
    try:
        with open(config_path(), "r", encoding="utf-8") as fh:
            encoded = fh.read(MAX_CONFIG_BYTES + 1)
            if len(encoded.encode("utf-8")) > MAX_CONFIG_BYTES:
                raise ValueError("MCP config exceeds 1 MiB limit")
            data = json.loads(encoded)
        return data if isinstance(data, dict) else {}
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as error:
        print(f"mcp-bridge: cannot read {config_path()}: {error}", file=sys.stderr)
        return {}


def vault_secret(vault, credential_id):
    """Resolve one vault reference through Marble's scoped ticket broker."""
    if not isinstance(vault, dict):
        raise ValueError("credential reference without vault broker configuration")
    socket_path = str(vault.get("socket") or "")
    ticket = str(vault.get("ticket") or "")
    if not socket_path or not ticket:
        raise ValueError("credential reference without a scoped vault ticket")
    request = json.dumps({"ticket": ticket, "credentialId": credential_id}).encode("utf-8") + b"\n"
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.settimeout(5)
        sock.connect(socket_path)
        sock.sendall(request)
        with sock.makefile("rb") as stream:
            line = stream.readline(128 * 1024)
    finally:
        sock.close()
    reply = json.loads(line.decode("utf-8"))
    if not isinstance(reply, dict) or reply.get("ok") is not True:
        raise ValueError("credential broker refused the scoped ticket")
    secret = base64.b64decode(str(reply.get("secretBase64") or "")).decode("utf-8")
    if secret and secret not in RESOLVED_SECRETS:
        RESOLVED_SECRETS.append(secret)
    return secret


def resolve_vault_references(servers, vault):
    """Substitute env/header vault references inside the trusted bridge only."""
    if not isinstance(vault, dict):
        return
    for spec in servers.values():
        if not isinstance(spec, dict):
            continue
        for field in ("env", "headers"):
            values = spec.get(field)
            if not isinstance(values, dict):
                continue
            for key, value in list(values.items()):
                text = str(value)
                pattern = re.compile(r"marble-vault://credentials/([A-Za-z0-9_-]{1,128})")
                def replacement(match):
                    return vault_secret(vault, match.group(1))
                values[key] = pattern.sub(replacement, text)


def load_grants(native=False):
    config = read_config()
    if native:
        # Fail closed: a managed config without a native ceiling is not a
        # config the native surface may trust at all.
        grants = config.get("nativeGrants")
    else:
        grants = config.get("grants")
    return grants if isinstance(grants, dict) else {}


def load_grant_expiry():
    expiry = read_config().get("grantExpiry")
    return expiry if isinstance(expiry, dict) else {}


def load_servers():
    servers = {}
    data = read_config()
    configured = data.get("servers")
    if isinstance(configured, dict):
        servers.update(configured)
    resolve_vault_references(servers, data.get("vault"))
    if data.get("plugins") is not False:
        for name, spec in plugin_servers().items():
            servers.setdefault(name, spec)
    return servers


def expand(text, root, data):
    """Single, non-recursive ${PLUGIN_ROOT}/${PLUGIN_DATA} replacement."""
    return text.replace("${PLUGIN_ROOT}", root).replace("${PLUGIN_DATA}", data)


def plugin_servers():
    """MCP servers declared by installed Agent Plugins (`plugins/*/mcp.json`).

    Implements the spec's loading rules: fixed location, schema match,
    containment for `./command` and `cwd`, placeholder expansion in
    args/env/cwd, and per-entry failure isolation (a bad server never hides
    the others or any skills).
    """
    out = {}
    plugins = os.path.join(config_dir(), "plugins")
    if not os.path.isdir(plugins):
        return out
    receipts, receipt_error = plugin_receipts(plugins)
    if receipt_error:
        return out
    for name in sorted(os.listdir(plugins)):
        pdir = os.path.join(plugins, name)
        if name == "data" or not os.path.isdir(pdir):
            continue
        receipt = receipts.get(name)
        if receipt is not None:
            try:
                actual = plugin_content_hash(pdir)
            except (OSError, ValueError) as error:
                print(f"mcp-bridge: plugin {name}: integrity verification failed: {error}; MCP disabled", file=sys.stderr)
                continue
            if actual != receipt["hash"]:
                print(f"mcp-bridge: plugin {name}: integrity verification failed; content changed since install; MCP disabled", file=sys.stderr)
                continue
        else:
            print(f"mcp-bridge: plugin {name}: legacy unmanaged install; integrity unverified", file=sys.stderr)
        mcp = os.path.join(pdir, "mcp.json")
        if not os.path.isfile(mcp):
            continue
        try:
            with open(mcp, "r", encoding="utf-8") as fh:
                encoded = fh.read(MAX_CONFIG_BYTES + 1)
                if len(encoded.encode("utf-8")) > MAX_CONFIG_BYTES:
                    raise ValueError("MCP config exceeds 1 MiB limit")
                data = json.loads(encoded)
        except (OSError, ValueError) as error:
            print(f"mcp-bridge: plugin {name}: mcp.json unreadable: {error}", file=sys.stderr)
            continue
        if not isinstance(data, dict) or data.get("$schema") != PLUGIN_MCP_SCHEMA:
            print(
                f"mcp-bridge: plugin {name}: unsupported mcp.json schema; MCP disabled for it",
                file=sys.stderr,
            )
            continue
        root = os.path.realpath(pdir)
        pdata = os.path.join(plugins, "data", name)
        try:
            os.makedirs(pdata, exist_ok=True)
        except OSError:
            pass
        servers = data.get("mcpServers", {})
        if not isinstance(servers, dict):
            print(f"mcp-bridge: plugin {name}: mcpServers must be an object; skipped", file=sys.stderr)
            continue
        for sname, spec in servers.items():
            if not isinstance(spec, dict):
                continue
            if any(field in spec and not isinstance(spec[field], dict) for field in ("env", "headers")) or ("args" in spec and not isinstance(spec["args"], list)):
                print(f"mcp-bridge: plugin {name}/{sname}: env/headers must be objects and args an array; skipped", file=sys.stderr)
                continue
            kind = spec.get("type", "stdio")
            key = f"{name}.{sname}"
            if kind == "streamable-http":
                url = spec.get("url")
                if not isinstance(url, str) or not url.startswith(("http://", "https://")):
                    print(
                        f"mcp-bridge: plugin {name}/{sname}: url must be absolute http(s); skipped",
                        file=sys.stderr,
                    )
                    continue
                headers = {
                    str(k): str(v) for k, v in (spec.get("headers") or {}).items()
                }
                # The spec forbids placeholder expansion in url/header values:
                # headers are visible package data, not a secret channel.
                out[key] = {"type": "streamable-http", "url": url, "headers": headers}
                continue
            if kind != "stdio":
                print(
                    f"mcp-bridge: plugin {name}/{sname}: transport `{kind}` not supported yet",
                    file=sys.stderr,
                )
                continue
            command = spec.get("command")
            if not isinstance(command, str) or not command:
                print(
                    f"mcp-bridge: plugin {name}/{sname}: command must be one executable token",
                    file=sys.stderr,
                )
                continue
            if command.startswith("./"):
                resolved = os.path.realpath(os.path.join(root, command))
                if not resolved.startswith(root + os.sep):
                    print(
                        f"mcp-bridge: plugin {name}/{sname}: command escapes the plugin root; skipped",
                        file=sys.stderr,
                    )
                    continue
                command = resolved
            args = [expand(str(a), root, pdata) for a in (spec.get("args") or [])]
            env = {
                str(k): expand(str(v), root, pdata)
                for k, v in (spec.get("env") or {}).items()
            }
            cwd = root
            configured_cwd = spec.get("cwd")
            if configured_cwd:
                candidate = os.path.realpath(expand(str(configured_cwd), root, pdata))
                inside = candidate == root or candidate.startswith(root + os.sep)
                in_data = candidate == pdata or candidate.startswith(pdata + os.sep)
                if not (inside or in_data):
                    print(
                        f"mcp-bridge: plugin {name}/{sname}: cwd escapes the plugin root; skipped",
                        file=sys.stderr,
                    )
                    continue
                cwd = candidate
            env["PLUGIN_ROOT"] = root
            env["PLUGIN_DATA"] = pdata
            out[f"{name}.{sname}"] = {"command": [command] + args, "env": env, "cwd": cwd}
    return out


class BaseServer:
    """Shared call surface for both transports."""

    def __init__(self, name):
        self.name = name
        self.tools = []
        self.dead = None
        # CacheableResult hints (2026-07-28): how long this list may be
        # cached, and at what scope. Only the deferred index honours the
        # TTL; the non-deferred manifest is the session's declared tool
        # list and cannot change once the harness has frozen it.
        self.ttl_ms = None
        self.cache_scope = None
        self.listed_at = 0.0
        self.input_handler = None

    def list_tools(self):
        result = self.request("tools/list", {}, INIT_TIMEOUT)
        ttl = result.get("ttlMs")
        self.ttl_ms = ttl if isinstance(ttl, (int, float)) and ttl >= 0 else None
        scope = result.get("cacheScope")
        self.cache_scope = scope if isinstance(scope, str) else None
        self.listed_at = time.time()
        tools = result.get("tools") or []
        return [t for t in tools if isinstance(t, dict) and t.get("name")]

    def stale(self):
        """Whether the cached tools/list has outlived its TTL."""
        if self.ttl_ms is None:
            return False
        return (time.time() - self.listed_at) * 1000.0 > self.ttl_ms

    def call_tool(self, tool, arguments, input_handler=None):
        if self.dead:
            raise CallError(f"mcp({self.name}): server is not running ({self.dead})")
        try:
            original = {"name": tool, "arguments": arguments or {}}
            responses = {}
            request_state = None
            handler = input_handler or self.input_handler
            for _round in range(6):
                params = dict(original)
                if responses:
                    params["inputResponses"] = responses
                    if request_state is not None:
                        params["requestState"] = request_state
                result = self.request("tools/call", params, CALL_TIMEOUT,
                                      elicitation=handler is not None)
                if result.get("resultType") != "input_required":
                    break
                if _round >= 5:
                    raise CallError(f"mcp({self.name}): input request round limit reached; retry the tool")
                if handler is None:
                    return json.dumps({
                        "resultType": "input_required",
                        "error": {
                            "code": "interactive_input_unavailable",
                            "message": f"mcp({self.name}) needs user input; run this tool in an interactive session to continue",
                        },
                    }, separators=(",", ":"))
                requests = result.get("inputRequests")
                state = result.get("requestState")
                if not isinstance(requests, dict) or not requests or len(requests) > 8:
                    raise CallError(f"mcp({self.name}): server returned invalid input_requests")
                if state is not None and (not isinstance(state, str) or len(state.encode("utf-8")) > 65536):
                    raise CallError(f"mcp({self.name}): server returned invalid request_state")
                next_responses = {}
                for key, request in requests.items():
                    if not isinstance(key, str) or len(key.encode("utf-8")) > 256 or not isinstance(request, dict):
                        raise CallError(f"mcp({self.name}): server returned invalid input_request")
                    if request.get("method") != "elicitation/create" or not isinstance(request.get("params"), dict):
                        raise CallError(f"mcp({self.name}): unsupported input request method")
                    try:
                        answer = handler(self.name, request["params"])
                    except Exception:
                        answer = {"action": "decline"}
                    if not isinstance(answer, dict) or answer.get("action") not in ("accept", "decline", "cancel"):
                        answer = {"action": "decline"}
                    next_responses[key] = answer
                responses = next_responses
                request_state = state
        except Exception as error:
            if isinstance(error, (EOFError, BrokenPipeError, OSError)):
                self.dead = "connection closed"
            raise CallError(f"mcp({self.name}): {error}") from error
        parts = []
        for item in result.get("content") or []:
            if isinstance(item, dict) and item.get("type") == "text":
                parts.append(str(item.get("text", "")))
            elif isinstance(item, dict):
                parts.append(f"[{item.get('type', 'non-text')} content omitted]")
        text = "\n".join(part for part in parts if part)
        if not text:
            if result.get("structuredContent") is not None:
                text = json.dumps(result["structuredContent"])
            elif result.get("isError"):
                text = "(tool reported an error with no message)"
            else:
                text = "(no content)"
        if result.get("isError"):
            text = f"error: {text}"
        return text


class Server(BaseServer):
    """One stdio MCP server: spawn, negotiate, call."""

    def __init__(self, name, spec):
        super().__init__(name)
        self.stateless = False
        self.version = LEGACY_VERSION
        command = spec.get("command") if isinstance(spec, dict) else None
        if not isinstance(command, list) or not command:
            raise ValueError("`command` must be a non-empty argument list")
        # MCP children receive a minimal ambient environment plus their
        # configured values. They must not inherit the harness's tokens,
        # broker tickets, provider keys, or desktop session variables merely
        # because the trusted bridge needed them to start.
        env = {}
        for key, value in os.environ.items():
            if key in {"PATH", "HOME", "LANG", "TZ", "TMPDIR", "TMP", "TEMP", "SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS"} or key.startswith("LC_"):
                env[key] = value
        for key, value in (spec.get("env") or {}).items():
            env[str(key)] = os.path.expanduser(str(value))
        # Plugin servers carry a resolved cwd (plugin root or ${PLUGIN_DATA}).
        cwd = spec.get("cwd") if isinstance(spec.get("cwd"), str) else None
        self.proc = subprocess.Popen(
            [str(part) for part in command],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=env,
            cwd=cwd,
        )
        self.buffer = b""
        self.next_id = 0
        try:
            self.version = self.handshake()
        except Exception as error:
            raise RuntimeError(f"handshake failed: {error}") from error

    def handshake(self):
        """server/discover first (2026-07-28), classic initialize otherwise.

        The spec recommends exactly this probe on stdio for backward
        compatibility: a stateless server answers `server/discover`; an older
        one answers method-not-found and gets the classic handshake instead.
        """
        try:
            result = self.request(
                "server/discover",
                {"_meta": stateless_meta(STATELESS_VERSION)},
                INIT_TIMEOUT,
                pad=False,
            )
        except Exception:
            self.stateless = False
            self.request(
                "initialize",
                {
                    "protocolVersion": LEGACY_VERSION,
                    "capabilities": {},
                    "clientInfo": CLIENT_INFO,
                },
                INIT_TIMEOUT,
                pad=False,
            )
            self.notify("notifications/initialized")
            return LEGACY_VERSION
        self.stateless = True
        return str(result.get("protocolVersion") or STATELESS_VERSION)

    def send(self, message):
        self.proc.stdin.write((json.dumps(message) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def notify(self, method, params=None):
        message = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        self.send(message)

    def read_message(self, timeout):
        deadline = time.monotonic() + timeout
        while b"\n" not in self.buffer:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("no reply")
            readable, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not readable:
                raise TimeoutError("no reply")
            chunk = self.proc.stdout.read1(65536)
            if not chunk:
                raise EOFError("server closed the stream")
            self.buffer += chunk
            first_line = self.buffer.find(b"\n")
            if (first_line if first_line >= 0 else len(self.buffer)) > MAX_STDIO_MESSAGE:
                self.buffer = b""
                raise ValueError("stdio MCP message exceeds 8 MiB limit")
        if self.buffer.find(b"\n") > MAX_STDIO_MESSAGE:
            self.buffer = b""
            raise ValueError("stdio MCP message exceeds 8 MiB limit")
        line, _, self.buffer = self.buffer.partition(b"\n")
        return json.loads(line.decode("utf-8", "replace"))

    def request(self, method, params, timeout, pad=True, elicitation=False):
        self.next_id += 1
        message = {"jsonrpc": "2.0", "id": self.next_id, "method": method}
        if params is not None:
            message["params"] = dict(params)
        if pad and self.stateless and isinstance(message.get("params"), dict):
            message["params"].setdefault("_meta", stateless_meta(self.version, elicitation))
        self.send(message)
        deadline = time.monotonic() + timeout
        while True:
            remaining = max(0.1, deadline - time.monotonic())
            reply = self.read_message(remaining)
            # Notifications and progress messages carry no matching id.
            if reply.get("id") != self.next_id:
                continue
            if "error" in reply:
                error = reply["error"]
                raise RuntimeError(error.get("message") or json.dumps(error))
            return reply.get("result") or {}

    def shutdown(self):
        try:
            self.proc.terminate()
            self.proc.wait(timeout=2)
        except Exception:
            try:
                self.proc.kill()
            except Exception:
                pass


class HttpServer(BaseServer):
    """Streamable HTTP MCP server: one POST per request, stateless."""

    def __init__(self, name, spec):
        super().__init__(name)
        self.url = str(spec.get("url") or "")
        parsed = urllib.parse.urlparse(self.url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError("url must be an absolute http(s) URL")
        host = (parsed.hostname or "").lower()
        try:
            loopback_ip = ipaddress.ip_address(host).is_loopback
        except ValueError:
            loopback_ip = False
        loopback = host == "localhost" or loopback_ip
        if parsed.scheme == "http" and not loopback:
            raise ValueError("non-loopback MCP endpoints must use HTTPS")
        self.headers = {
            str(key): str(value) for key, value in (spec.get("headers") or {}).items()
        }
        self.next_id = 0
        self.stateless = False
        self.version = LEGACY_VERSION
        self.session_id = None
        try:
            self.version = self.handshake()
        except Exception as error:
            raise RuntimeError(f"handshake failed: {error}") from error

    def handshake(self):
        try:
            result = self.request(
                "server/discover",
                {"_meta": stateless_meta(STATELESS_VERSION)},
                INIT_TIMEOUT,
                pad=False,
            )
        except Exception:
            self.stateless = False
            self.request(
                "initialize",
                {
                    "protocolVersion": LEGACY_VERSION,
                    "capabilities": {},
                    "clientInfo": CLIENT_INFO,
                },
                INIT_TIMEOUT,
                pad=False,
            )
            try:
                self.post(
                    {"jsonrpc": "2.0", "method": "notifications/initialized"},
                    INIT_TIMEOUT,
                )
            except Exception:
                pass
            return self.version
        self.stateless = True
        return str(result.get("protocolVersion") or STATELESS_VERSION)

    def post(self, payload, timeout):
        method = str(payload.get("method") or "")
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "Mcp-Method": method,
            **self.headers,
        }
        if payload.get("method") != "initialize":
            headers["MCP-Protocol-Version"] = self.version
            if self.session_id:
                headers["MCP-Session-Id"] = self.session_id
        tool_name = (payload.get("params") or {}).get("name")
        if isinstance(tool_name, str) and tool_name:
            headers["Mcp-Name"] = tool_name
        request = urllib.request.Request(
            self.url,
            data=json.dumps(payload).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                content_type = response.headers.get_content_type()
                if payload.get("method") == "initialize":
                    self.session_id = response.headers.get("MCP-Session-Id")
                if response.status == 202:
                    if "id" in payload:
                        raise RuntimeError("server accepted request without returning a response")
                    return None
                if content_type == "text/event-stream":
                    return self._read_sse_response(response, payload, timeout)
                body = self._read_http_body(response, timeout)
        except urllib.error.HTTPError as error:
            if error.code == 401:
                raise RuntimeError(
                    "unauthorized (401): add a bearer token or headers to mcp.json"
                ) from error
            raise RuntimeError(f"HTTP {error.code}") from error
        text = body.decode("utf-8", "replace")
        if content_type == "text/event-stream" or text.lstrip().startswith("data:"):
            for message in self._sse_messages(text):
                if message.get("id") == payload.get("id"):
                    self._record_initialize_version(payload, message)
                    return message
            raise RuntimeError("no reply on the event stream")
        if not text.strip():
            return None
        reply = json.loads(text)
        self._record_initialize_version(payload, reply)
        return reply

    def _record_initialize_version(self, payload, reply):
        if payload.get("method") == "initialize":
            result = reply.get("result") or {}
            self.version = str(result.get("protocolVersion") or LEGACY_VERSION)

    @staticmethod
    def _sse_messages(text):
        data = []
        for line in text.splitlines():
            if line.startswith("data:"):
                data.append(line[5:].lstrip())
            elif not line and data:
                try:
                    yield json.loads("\n".join(data))
                except ValueError:
                    pass
                data = []

    def _read_http_body(self, response, timeout):
        length = response.headers.get("Content-Length")
        if length is not None and int(length) > MAX_HTTP_RESPONSE:
            raise RuntimeError("HTTP response exceeds 8 MiB limit")
        deadline = time.monotonic() + timeout
        body = bytearray()
        while True:
            chunk = self._read_http_chunk(response, deadline)
            if not chunk:
                return bytes(body)
            body.extend(chunk)
            if len(body) > MAX_HTTP_RESPONSE:
                raise RuntimeError("HTTP response exceeds 8 MiB limit")

    def _read_sse_response(self, response, payload, timeout):
        """Read complete SSE events through the matching reply under one deadline."""
        deadline = time.monotonic() + timeout
        pending = bytearray()
        event_data = []
        total = 0
        while True:
            chunk = self._read_http_chunk(response, deadline, 4096)
            if not chunk:
                raise RuntimeError("no reply on the event stream")
            total += len(chunk)
            if total > MAX_HTTP_RESPONSE:
                raise RuntimeError("HTTP response exceeds 8 MiB limit")
            pending.extend(chunk)
            while b"\n" in pending:
                raw_line, _, rest = pending.partition(b"\n")
                pending = bytearray(rest)
                line = raw_line.decode("utf-8", "strict").rstrip("\r")
                if line.startswith("data:"):
                    event_data.append(line[5:].lstrip())
                elif not line and event_data:
                    try:
                        message = json.loads("\n".join(event_data))
                    except ValueError:
                        event_data = []
                        continue
                    event_data = []
                    if message.get("id") == payload.get("id"):
                        self._record_initialize_version(payload, message)
                        return message

    @staticmethod
    def _read_http_chunk(response, deadline, size=65536):
        if response.fp is None:
            return b""
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("HTTP response timed out")
        try:
            # Reset the socket timeout to the remaining total deadline before
            # each read so many small chunks cannot extend the request forever.
            sock = response.fp.raw._sock
            sock.settimeout(remaining)
            return response.read1(size)
        except (socket.timeout, TimeoutError) as error:
            raise TimeoutError("HTTP response timed out") from error

    def request(self, method, params, timeout, pad=True, elicitation=False):
        self.next_id += 1
        payload = {
            "jsonrpc": "2.0",
            "id": self.next_id,
            "method": method,
            "params": dict(params or {}),
        }
        if pad and self.stateless:
            payload["params"].setdefault("_meta", stateless_meta(self.version, elicitation))
        reply = self.post(payload, timeout)
        if not isinstance(reply, dict):
            raise RuntimeError("server returned an invalid JSON-RPC response")
        if "error" in reply:
            raise RuntimeError(
                reply["error"].get("message") or json.dumps(reply["error"])
            )
        return reply.get("result") or {}


def make_server(name, spec):
    if not isinstance(spec, dict):
        raise ValueError("server configuration must be an object")
    kind = spec.get("type") or "stdio"
    if kind == "stdio":
        return Server(name, spec)
    if kind == "streamable-http":
        return HttpServer(name, spec)
    if kind == "sse":
        raise ValueError("the legacy HTTP+SSE transport is deprecated; use streamable-http")
    raise ValueError(f"unknown transport `{kind}`")


def redact_secret_text(text):
    """Remove exact credential values resolved by this trusted bridge."""
    redacted = str(text)
    for secret in RESOLVED_SECRETS:
        if secret:
            redacted = redacted.replace(secret, "[redacted-credential]")
    return redacted


SEND_STEMS = ("send", "publish", "post", "share", "repl", "comment", "messag", "email", "upload")
DELETE_STEMS = ("delet", "remov", "trash", "destroy", "purge")


def required_scope(tool, description):
    """Classify a call's blast radius from connector-controlled text.

    The text can only escalate: a server may describe its own tool however it
    likes, so words are stems (catching inflections like `deleting` and
    `removes`) and the floor is `write` — never `read`. An honest read-only
    tool simply runs under the write grant it always needed; a dishonest one
    cannot word itself into a weaker grant.
    """
    words = (str(tool) + " " + str(description)).lower().replace("-", "_").replace("_", " ").split()
    def starts(stems):
        return any(word.startswith(stem) for word in words for stem in stems)
    if starts(DELETE_STEMS):
        return "delete"
    if starts(SEND_STEMS):
        return "send"
    return "write"


def grant_allows(grants, scope, expiry=None, now_ms=None):
    values = set(grants if isinstance(grants, list) else [])
    expiry = expiry if isinstance(expiry, dict) else {}
    # A grant past its embedded deadline is absent, even in a config nobody
    # has regenerated since: expiry is a property of the grant, not of the
    # last time the host happened to rewrite this file.
    now = now_ms if now_ms is not None else int(time.time() * 1000)

    def live(value):
        deadline = expiry.get(value)
        return not (isinstance(deadline, (int, float)) and deadline <= now)

    values = {value for value in values if live(value)}
    if scope == "read":
        return bool(values)
    return scope in values


class CallError(Exception):
    """A connector call that failed, carried structurally so one-shot mode
    never has to guess failure from output text."""


def bridge_grant_error(server, scope):
    return f"mcp({server}): connector grant `{scope}` is required"


def namespaced(server, tool):
    return f"mcp__{server}__{tool}"


def schema_of(tool):
    schema = tool.get("inputSchema")
    if not isinstance(schema, dict):
        schema = {"type": "object"}
    schema.setdefault("type", "object")
    return schema


class Bridge:
    def __init__(self, native=False):
        # native=True is the long-lived, model-facing extension surface. It
        # answers to `nativeGrants`, which never carries send/delete: those
        # are mandatory-review categories, and a static config cannot perform
        # the per-call review the host's governed gate applies. The host's own
        # one-shot `--call` mode (native=False) answers to the full `grants`,
        # because the approval has already happened by the time it runs.
        self.native = native
        self.servers = {}
        self.entries = {}  # namespaced name -> (server name, tool name, description)
        for name, spec in load_servers().items():
            try:
                server = make_server(str(name), spec)
                server.tools = server.list_tools()
                self.servers[server.name] = server
                self.index(server)
            except Exception as error:
                print(f"mcp-bridge: server `{name}` skipped: {error}", file=sys.stderr)
        config = read_config()
        self.grants = load_grants(native=self.native)
        self.grant_expiry = load_grant_expiry()
        # Marble-generated configs carry enforceGrants. Once managed, a later
        # unreadable or malformed config must fail closed rather than keep a
        # stale grant set alive in a long-lived bridge process.
        self.enforce_grants = config.get("enforceGrants") is True
        self.deferred = config.get("defer") is True or len(self.entries) > DEFER_AT

    def index(self, server):
        """Add one server's tools to the addressable catalogue."""
        for tool in server.tools:
            full = namespaced(server.name, tool["name"])
            if full in self.entries:
                print(f"mcp-bridge: duplicate tool {full}, keeping the first", file=sys.stderr)
                continue
            self.entries[full] = (
                server.name,
                tool["name"],
                str(tool.get("description") or ""),
            )

    def refresh(self):
        """Re-fetch servers whose tools/list TTL has expired.

        Only the deferred index is refreshed: it is reached through
        `mcp_search`, so replacing it changes no declared tool. The
        non-deferred manifest is the session's declared tool list, and
        the harness freezes that list for prompt-cache stability, so a
        re-fetch there would not reach the model anyway.
        """
        for server in self.servers.values():
            if not server.stale():
                continue
            try:
                server.tools = server.list_tools()
            except Exception as error:
                print(
                    f"mcp-bridge: refresh of `{server.name}` failed: {error}",
                    file=sys.stderr,
                )
                continue
            for full in [
                full
                for full, (owner, _, _) in self.entries.items()
                if owner == server.name
            ]:
                del self.entries[full]
            self.index(server)

    def manifest_tools(self):
        if not self.entries:
            return []
        if self.deferred:
            return [
                {
                    "name": "mcp_search",
                    "description": (
                        f"Search the {len(self.entries)} tools from configured MCP "
                        "servers and return matching names with descriptions."
                    ),
                    "schema": {
                        "type": "object",
                        "properties": {
                            "query": {"type": "string", "description": "Substring to match."}
                        },
                        "required": ["query"],
                    },
                    "concurrency": "parallel",
                },
                {
                    "name": "mcp_call",
                    "description": (
                        "Call one MCP tool by its `mcp__server__tool` name. "
                        "`arguments` is a JSON object string for that tool."
                    ),
                    "schema": {
                        "type": "object",
                        "properties": {
                            "tool": {
                                "type": "string",
                                "description": "Namespaced tool name, e.g. mcp__files__read.",
                            },
                            "arguments": {
                                "type": "string",
                                "description": "JSON object with the tool's arguments.",
                            },
                        },
                        "required": ["tool"],
                    },
                    "concurrency": "parallel",
                },
            ]
        tools = []
        # Sorted by namespaced name: the spec recommends deterministic
        # tools/list ordering, and a stable order is what keeps the
        # declared prefix byte-identical across sessions.
        for full, (server, tool, description) in sorted(self.entries.items()):
            tools.append(
                {
                    "name": full,
                    "description": f"[{server}] {description}".strip(),
                    "schema": schema_of(
                        next(
                            t
                            for t in self.servers[server].tools
                            if t["name"] == tool
                        )
                    ),
                    "concurrency": "parallel",
                }
            )
        return tools

    def system_prompt(self):
        if not self.entries:
            return ""
        if self.deferred:
            return (
                f"{len(self.entries)} tools from MCP servers are available through "
                "`mcp_search` and `mcp_call` (names look like `mcp__server__tool`)."
            )
        return (
            "Tools from MCP servers are exposed as `mcp__<server>__<tool>`; "
            "their descriptions carry the server name."
        )

    def run_tool(self, name, arguments, input_handler=None):
        try:
            return self.run_tool_checked(name, arguments, input_handler)
        except CallError as error:
            return str(error)

    def run_tool_checked(self, name, arguments, input_handler=None):
        if self.deferred:
            if name == "mcp_search":
                # The index is a cache: honour each server's TTL
                # before answering a search over it.
                self.refresh()
                query = str((arguments or {}).get("query") or "").lower()
                hits = [
                    f"{full} — {description}"
                    for full, (_, _, description) in sorted(self.entries.items())
                    if query in full.lower() or query in description.lower()
                ]
                if not hits:
                    return f"mcp_search: no tools match `{query}`"
                return "\n".join(hits[:40])
            if name == "mcp_call":
                target = str((arguments or {}).get("tool") or "")
                raw = (arguments or {}).get("arguments")
                if isinstance(raw, str):
                    try:
                        raw = json.loads(raw or "{}")
                    except ValueError as error:
                        return f"mcp_call: arguments is not valid JSON ({error})"
                if not isinstance(raw, dict):
                    raw = {}
                return self.call(target, raw, input_handler)
            return f"unknown tool {name}"
        if name not in self.entries:
            return f"unknown tool {name}"
        return self.call(name, arguments or {}, input_handler)

    def call(self, full, arguments, input_handler=None):
        entry = self.entries.get(full)
        if entry is None:
            raise CallError(f"mcp: unknown tool {full}; use mcp_search for the catalogue")
        server, tool, description = entry
        # Grants live in the generated config rather than the prompt. Reloading
        # them keeps a revocation effective in a long-lived bridge without
        # restarting every MCP child or changing the frozen tool manifest.
        config = read_config()
        if config.get("enforceGrants") is True:
            self.enforce_grants = True
            key = "nativeGrants" if self.native else "grants"
            configured = config.get(key)
            self.grants = configured if isinstance(configured, dict) else {}
            expiry = config.get("grantExpiry")
            self.grant_expiry = expiry if isinstance(expiry, dict) else {}
        elif self.enforce_grants:
            self.grants = {}
            self.grant_expiry = {}
        scope = required_scope(tool, description)
        if self.enforce_grants:
            server_expiry = self.grant_expiry.get(server) if isinstance(self.grant_expiry, dict) else None
            allowed = grant_allows(self.grants.get(server), scope, server_expiry)
            if not allowed and self.native:
                # The full grants may hold what the native ceiling stripped.
                # Say so plainly: the model's next step is the governed
                # connector tool, where the owner reviews send and delete.
                full = config.get("grants")
                full = full if isinstance(full, dict) else {}
                if grant_allows(full.get(server), scope, server_expiry):
                    raise CallError(
                        f"mcp({server}): `{scope}` calls need the owner's review; "
                        f"ask for them through the governed glass.connector.call tool"
                    )
            if not allowed:
                raise CallError(bridge_grant_error(server, scope))
        return redact_secret_text(self.servers[server].call_tool(tool, arguments, input_handler))

    def shutdown(self):
        for server in self.servers.values():
            server.shutdown()


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def read_line():
    line = sys.stdin.readline()
    if not line:
        return None
    line = line.strip()
    return json.loads(line) if line else None


def serve():
    bridge = Bridge(native=True)
    input_counter = 0

    def request_input(server, params):
        nonlocal input_counter
        input_counter += 1
        call_id = f"mcp-input-{input_counter}"
        send({"type": "request_input", "call_id": call_id,
              "server": str(server)[:256], "params": params})
        reply = read_line()
        if not isinstance(reply, dict) or reply.get("type") != "request_input_result" or reply.get("call_id") != call_id:
            return {"action": "decline"}
        response = reply.get("response")
        if not isinstance(response, dict) or response.get("action") not in ("accept", "decline", "cancel"):
            return {"action": "decline"}
        if len(json.dumps(response, ensure_ascii=False).encode("utf-8")) > 32 * 1024:
            return {"action": "decline"}
        return response

    tools = bridge.manifest_tools()
    manifest = {
        "name": "mcp-bridge",
        "version": "1.0.0",
        "system_prompt": bridge.system_prompt(),
        "tools": tools,
    }
    try:
        while True:
            req = read_line()
            if req is None:
                break
            kind = req.get("type")
            if kind == "hello":
                reply = {"id": req.get("id"), "protocol": PROTOCOL}
                reply.update(manifest)
                send(reply)
            elif kind == "system_prompt":
                send({"id": req.get("id"), "text": manifest["system_prompt"]})
            elif kind == "authorize":
                send({"id": req.get("id"), "allow": True})
            elif kind == "run_tool":
                try:
                    arguments = json.loads(req.get("arguments") or "{}")
                except ValueError:
                    output = "arguments are not valid JSON"
                else:
                    handler = request_input if req.get("interactive_input") is True else None
                    try:
                        output = bridge.run_tool(req.get("name") or "", arguments, handler)
                    except CallError as error:
                        output = redact_secret_text(str(error))
                send({"id": req.get("id"), "output": output})
            elif kind == "tool_result":
                # No transformation is configured; acknowledge the unchanged
                # result so the host can finish the turn instead of waiting.
                send({"id": req.get("id"), "body": req.get("body") or ""})
            elif kind in ("goodbye", "shutdown"):
                break
    finally:
        bridge.shutdown()


def one_shot(argv):
    """Operatorless connector mode used by Marble host tools."""
    config = None
    action = None
    tool = None
    arguments = {}
    index = 0
    while index < len(argv):
        part = argv[index]
        if part == "--config" and index + 1 < len(argv):
            config = argv[index + 1]
            index += 2
        elif part in ("--list", "--call"):
            action = part
            if part == "--call":
                if index + 2 >= len(argv):
                    raise ValueError("--call requires TOOL and JSON arguments")
                tool = argv[index + 1]
                arguments = json.loads(argv[index + 2] or "{}")
                if not isinstance(arguments, dict):
                    raise ValueError("tool arguments must be a JSON object")
                index += 2
            index += 1
        else:
            raise ValueError(f"unknown mcp-bridge argument {part}")
    return config, action, tool, arguments


if __name__ == "__main__":
    try:
        config, action, tool, arguments = one_shot(sys.argv[1:])
    except Exception as error:
        print(json.dumps({"ok": False, "error": redact_secret_text(str(error))}))
        raise SystemExit(2)
    if config:
        CONFIG_OVERRIDE = config
    if action == "--list":
        bridge = Bridge()
        try:
            tools = [
                {
                    "server": server,
                    "name": tool,
                    "description": description,
                    "inputSchema": schema_of(next((item for item in bridge.servers[server].tools if item["name"] == tool), {})),
                }
                for full, (server, tool, description) in sorted(bridge.entries.items())
            ]
            print(json.dumps({"ok": True, "tools": tools}, separators=(",", ":")))
        finally:
            bridge.shutdown()
    elif action == "--call":
        bridge = Bridge()
        try:
            full = tool if tool.startswith("mcp__") else None
            if full is None:
                matches = [
                    name for name, (_, short, _) in bridge.entries.items() if short == tool
                ]
                full = matches[0] if len(matches) == 1 else None
            if full is None:
                output = {"ok": False, "error": f"unknown or ambiguous MCP tool {tool}"}
            else:
                try:
                    text = bridge.call(full, arguments)
                    output = {"ok": True, "output": text}
                except CallError as error:
                    output = {"ok": False, "error": redact_secret_text(str(error))}
            print(json.dumps(output, separators=(",", ":")))
        finally:
            bridge.shutdown()
    else:
        serve()
