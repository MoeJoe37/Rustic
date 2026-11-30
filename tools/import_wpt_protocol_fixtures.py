#!/usr/bin/env python3
"""Generate rustic-net's WPT cookie and HTTP cache fixtures from pinned WPT data.

Upstream WPT files at `WPT_REVISION` are vendored unmodified under
`crates/rustic-net/tests/fixtures/wpt/{cookies,http-cache}/`. Each source file
is verified against its pinned SHA-256, parsed into deterministic Rust test
tables in `crates/rustic-net/tests/fixtures/{cookie_cases.rs,http_cache_cases.rs}`,
and recorded with digests, counts, and documented exclusions in
`crates/rustic-net/tests/fixtures/protocol_manifest.json`.

    python3 tools/import_wpt_protocol_fixtures.py --wpt-dir /tmp/wpt-net  # sync + generate
    python3 tools/import_wpt_protocol_fixtures.py                         # regenerate from vendored
    python3 tools/import_wpt_protocol_fixtures.py --check                 # fail if outputs differ
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "crates/rustic-net/tests/fixtures"
WPT_ROOT = FIXTURES / "wpt"
WPT_REVISION = "cb97c571c3b1947e08b8615eeb4028a2794b23a4"

# (local relative path under fixtures/wpt/, upstream path in wpt, group)
COOKIE_SOURCES: list[tuple[str, str]] = [
    ("cookies/attributes/expires.html", "cookies/attributes/expires.html"),
    ("cookies/attributes/max-age.html", "cookies/attributes/max-age.html"),
    ("cookies/attributes/invalid.html", "cookies/attributes/invalid.html"),
    ("cookies/attributes/path.html", "cookies/attributes/path.html"),
    ("cookies/attributes/path-redirect.html", "cookies/attributes/path-redirect.html"),
    (
        "cookies/attributes/resources/domain-child.sub.html",
        "cookies/attributes/resources/domain-child.sub.html",
    ),
    ("cookies/attributes/secure.https.html", "cookies/attributes/secure.https.html"),
    (
        "cookies/attributes/resources/secure-non-secure-child.html",
        "cookies/attributes/resources/secure-non-secure-child.html",
    ),
    ("cookies/name/name.html", "cookies/name/name.html"),
    ("cookies/name/name-ctl.html", "cookies/name/name-ctl.html"),
    ("cookies/value/value.html", "cookies/value/value.html"),
    ("cookies/value/value-ctl.html", "cookies/value/value-ctl.html"),
    (
        "cookies/attributes/attributes-ctl.sub.html",
        "cookies/attributes/attributes-ctl.sub.html",
    ),
    (
        "cookies/ordering/resources/ordering-child.sub.html",
        "cookies/ordering/resources/ordering-child.sub.html",
    ),
    ("cookies/size/name-and-value.html", "cookies/size/name-and-value.html"),
    ("cookies/size/attributes.www.sub.html", "cookies/size/attributes.www.sub.html"),
    ("cookies/prefix/__secure.header.https.html", "cookies/prefix/__secure.header.https.html"),
    ("cookies/prefix/__secure.header.html", "cookies/prefix/__secure.header.html"),
    ("cookies/prefix/__host.header.https.html", "cookies/prefix/__host.header.https.html"),
    ("cookies/prefix/__host.header.html", "cookies/prefix/__host.header.html"),
    (
        "cookies/prefix/__host.explicit-path.https.window.js",
        "cookies/prefix/__host.explicit-path.https.window.js",
    ),
    (
        "cookies/resources/setSameSiteMultiAttribute.py",
        "cookies/resources/setSameSiteMultiAttribute.py",
    ),
    (
        "cookies/samesite/multiple-samesite-attributes.https.html",
        "cookies/samesite/multiple-samesite-attributes.https.html",
    ),
    (
        "cookies/partitioned-cookies/partitioned-cookies-samesite-attribute.https.html",
        "cookies/partitioned-cookies/partitioned-cookies-samesite-attribute.https.html",
    ),
    (
        "cookies/partitioned-cookies/resources/partitioned-cookies-samesite-attributes-embed.html",
        "cookies/partitioned-cookies/resources/partitioned-cookies-samesite-attributes-embed.html",
    ),
]

HTTP_CACHE_SOURCES: list[tuple[str, str]] = [
    ("http-cache/freshness.any.js", "fetch/http-cache/freshness.any.js"),
    ("http-cache/vary.any.js", "fetch/http-cache/vary.any.js"),
    ("http-cache/304-update.any.js", "fetch/http-cache/304-update.any.js"),
    ("http-cache/cc-request.any.js", "fetch/http-cache/cc-request.any.js"),
    ("http-cache/heuristic.any.js", "fetch/http-cache/heuristic.any.js"),
    ("http-cache/invalidate.any.js", "fetch/http-cache/invalidate.any.js"),
    ("http-cache/status.any.js", "fetch/http-cache/status.any.js"),
]

EXCLUDED_UPSTREAM_FILES: dict[str, str] = {
    "fetch/http-cache/cache-mode.any.js": (
        "Tests Fetch Request.cache mode header synthesis ('no-cache'/'no-store'), "
        "not yet modeled on FetchRequest."
    ),
    "fetch/http-cache/credentials.tentative.any.js": (
        "Tentative test (whatwg/fetch#1253) for splitting HTTP cache by credentials mode."
    ),
    "fetch/http-cache/no-vary-search.tentative.any.js": (
        "Tentative No-Vary-Search header draft not yet implemented."
    ),
    "fetch/http-cache/partial.any.js": (
        "HTTP 206 Partial Content / Range request cache assembly not yet implemented."
    ),
    "fetch/http-cache/post-patch.any.js": (
        "Optional RFC 9111 caching of POST/PATCH responses via Content-Location; "
        "browsers and rustic-net only cache GET."
    ),
}

HTTP_CACHE_TEMPLATES: dict[str, dict[str, Any]] = {
    "fresh": {
        "response_headers": [["Expires", 100000], ["Last-Modified", 0]],
    },
    "stale": {
        "response_headers": [["Expires", -5000], ["Last-Modified", -100000]],
    },
    "lcl_response": {
        "response_headers": [
            ["Location", "location_target"],
            ["Content-Location", "content_location_target"],
        ],
    },
    "location": {
        "query_arg": "location_target",
        "response_headers": [["Expires", 100000], ["Last-Modified", 0]],
    },
    "content_location": {
        "query_arg": "content_location_target",
        "response_headers": [["Expires", 100000], ["Last-Modified", 0]],
    },
}


# ---------------------------------------------------------------------------
# Minimal pure-Python JavaScript expression parser for WPT declarative tables
# ---------------------------------------------------------------------------


class JsParser:
    """Parse declarative JS arrays/objects/expressions from vendored WPT files."""

    def __init__(self, source: str, env: dict[str, Any] | None = None) -> None:
        self.src = source
        self.len = len(source)
        self.pos = 0
        self.env: dict[str, Any] = dict(env or {})

    def skip_ws_and_comments(self) -> None:
        while self.pos < self.len:
            ch = self.src[self.pos]
            if ch in " \t\r\n":
                self.pos += 1
            elif self.src.startswith("//", self.pos):
                end = self.src.find("\n", self.pos)
                self.pos = self.len if end == -1 else end + 1
            elif self.src.startswith("/*", self.pos):
                end = self.src.find("*/", self.pos + 2)
                if end == -1:
                    raise ValueError("unterminated block comment")
                self.pos = end + 2
            else:
                break

    def peek(self) -> str:
        self.skip_ws_and_comments()
        return self.src[self.pos] if self.pos < self.len else ""

    def expect(self, token: str) -> None:
        self.skip_ws_and_comments()
        if not self.src.startswith(token, self.pos):
            snippet = self.src[self.pos : self.pos + 30]
            raise ValueError(f"expected {token!r} at {self.pos}, got {snippet!r}")
        self.pos += len(token)

    def parse_expr(self) -> Any:
        return self.parse_additive()

    def parse_additive(self) -> Any:
        left = self.parse_multiplicative()
        while True:
            self.skip_ws_and_comments()
            if self.pos < self.len and self.src[self.pos] == "+":
                self.pos += 1
                right = self.parse_multiplicative()
                if isinstance(left, str) or isinstance(right, str):
                    left = str(left) + str(right)
                else:
                    left = left + right
            elif self.pos < self.len and self.src[self.pos] == "-":
                self.pos += 1
                right = self.parse_multiplicative()
                left = left - right
            else:
                break
        return left

    def parse_multiplicative(self) -> Any:
        left = self.parse_unary()
        while True:
            self.skip_ws_and_comments()
            if self.pos < self.len and self.src[self.pos] == "*":
                self.pos += 1
                right = self.parse_unary()
                left = left * right
            else:
                break
        return left

    def parse_unary(self) -> Any:
        self.skip_ws_and_comments()
        if self.pos < self.len and self.src[self.pos] == "-":
            self.pos += 1
            return -self.parse_unary()
        return self.parse_postfix()

    def parse_postfix(self) -> Any:
        value = self.parse_primary()
        while True:
            self.skip_ws_and_comments()
            if self.pos < self.len and self.src[self.pos] == ".":
                self.pos += 1
                method = self.parse_ident()
                self.expect("(")
                args = self.parse_arg_list()
                if method == "repeat" and isinstance(value, str):
                    value = value * int(args[0])
                elif method == "slice" and isinstance(value, str):
                    start = int(args[0])
                    end = int(args[1]) if len(args) > 1 else None
                    value = value[start:end]
                else:
                    raise ValueError(f"unsupported method call .{method}()")
            elif self.pos < self.len and self.src[self.pos] == "(":
                self.pos += 1
                args = self.parse_arg_list()
                if callable(value):
                    value = value(*args)
                else:
                    raise ValueError(f"cannot call {value!r}")
            else:
                break
        return value

    def parse_arg_list(self) -> list[Any]:
        args: list[Any] = []
        if self.peek() == ")":
            self.pos += 1
            return args
        while True:
            args.append(self.parse_expr())
            ch = self.peek()
            if ch == ",":
                self.pos += 1
                if self.peek() == ")":
                    self.pos += 1
                    return args
            elif ch == ")":
                self.pos += 1
                return args
            else:
                raise ValueError(f"expected ',' or ')' in call, got {ch!r}")

    def parse_primary(self) -> Any:
        ch = self.peek()
        if ch == "[":
            return self.parse_array()
        if ch == "{":
            return self.parse_object()
        if ch in ('"', "'"):
            return self.parse_quoted_string()
        if ch == "`":
            return self.parse_template_string()
        if ch == "(":
            self.pos += 1
            val = self.parse_expr()
            self.expect(")")
            return val
        if ch.isdigit():
            return self.parse_number()
        ident = self.parse_ident()
        if ident == "true":
            return True
        if ident == "false":
            return False
        if ident == "null":
            return None
        if ident == "undefined":
            return None
        if ident in self.env:
            return self.env[ident]
        raise ValueError(f"unknown JS identifier {ident!r} at {self.pos}")

    def parse_ident(self) -> str:
        self.skip_ws_and_comments()
        start = self.pos
        while self.pos < self.len and (
            self.src[self.pos].isalnum() or self.src[self.pos] in "_$"
        ):
            self.pos += 1
        if self.pos == start:
            snippet = self.src[self.pos : self.pos + 20]
            raise ValueError(f"expected identifier at {self.pos}, got {snippet!r}")
        return self.src[start : self.pos]

    def parse_number(self) -> int:
        start = self.pos
        while self.pos < self.len and self.src[self.pos].isdigit():
            self.pos += 1
        return int(self.src[start : self.pos])

    def _read_escape(self) -> str:
        ch = self.src[self.pos]
        self.pos += 1
        escapes = {"n": "\n", "r": "\r", "t": "\t", "\\": "\\", '"': '"', "'": "'", "`": "`"}
        if ch in escapes:
            return escapes[ch]
        if ch == "u":
            code = int(self.src[self.pos : self.pos + 4], 16)
            self.pos += 4
            return chr(code)
        if ch == "x":
            code = int(self.src[self.pos : self.pos + 2], 16)
            self.pos += 2
            return chr(code)
        return ch

    def parse_quoted_string(self) -> str:
        quote = self.src[self.pos]
        self.pos += 1
        out: list[str] = []
        while self.pos < self.len:
            ch = self.src[self.pos]
            self.pos += 1
            if ch == quote:
                return "".join(out)
            if ch == "\\":
                out.append(self._read_escape())
            else:
                out.append(ch)
        raise ValueError("unterminated string literal")

    def parse_template_string(self) -> str:
        self.pos += 1  # consume `
        out: list[str] = []
        while self.pos < self.len:
            ch = self.src[self.pos]
            if ch == "`":
                self.pos += 1
                return "".join(out)
            if ch == "\\":
                self.pos += 1
                out.append(self._read_escape())
            elif self.src.startswith("${", self.pos):
                self.pos += 2
                val = self.parse_expr()
                self.expect("}")
                out.append(str(val))
            else:
                out.append(ch)
                self.pos += 1
        raise ValueError("unterminated template literal")

    def parse_array(self) -> list[Any]:
        self.expect("[")
        items: list[Any] = []
        if self.peek() == "]":
            self.pos += 1
            return items
        while True:
            items.append(self.parse_expr())
            ch = self.peek()
            if ch == ",":
                self.pos += 1
                if self.peek() == "]":
                    self.pos += 1
                    return items
            elif ch == "]":
                self.pos += 1
                return items
            else:
                raise ValueError(f"expected ',' or ']' in array at {self.pos}, got {ch!r}")

    def parse_object(self) -> dict[str, Any]:
        self.expect("{")
        obj: dict[str, Any] = {}
        if self.peek() == "}":
            self.pos += 1
            return obj
        while True:
            ch = self.peek()
            if ch in ('"', "'"):
                key = self.parse_quoted_string()
            else:
                key = self.parse_ident()
            self.expect(":")
            obj[key] = self.parse_expr()
            ch = self.peek()
            if ch == ",":
                self.pos += 1
                if self.peek() == "}":
                    self.pos += 1
                    return obj
            elif ch == "}":
                self.pos += 1
                return obj
            else:
                raise ValueError(f"expected ',' or '}}' in object at {self.pos}, got {ch!r}")


def extract_js_var(source: str, var_name: str, env: dict[str, Any] | None = None) -> Any:
    match = re.search(rf"\b(?:const|var|let)\s+{re.escape(var_name)}\s*=\s*", source)
    if not match:
        raise ValueError(f"could not find variable {var_name!r}")
    parser = JsParser(source, env)
    parser.pos = match.end()
    return parser.parse_expr()


# ---------------------------------------------------------------------------
# Helpers matching WPT cookie-test.js and domain-child.sub.html
# ---------------------------------------------------------------------------


def cookie_string_with_lengths(name_len: int, value_len: int) -> str:
    return ("t" * int(name_len)) + "=" + ("1" * int(value_len))


def get_tld(domain: str) -> str:
    match = re.search(r"\.[a-z]+$", domain)
    if not match:
        raise ValueError(f"malformed domain: {domain}")
    return match.group(0)


def make_bizarre(domain: str) -> str:
    parts = domain.split(".")
    second = parts[-2]
    bizarre = "".join(ch.upper() if i % 2 == 1 else ch for i, ch in enumerate(second))
    parts[-2] = bizarre
    return ".".join(parts)


def change_tld(domain: str) -> str:
    parts = domain.split(".")
    parts[-1] += "zzz"
    return ".".join(parts)


def deterministic_http_content(key: Any) -> str:
    return f"wpt-body-{key}"


# ---------------------------------------------------------------------------
# Cookie case extraction
# ---------------------------------------------------------------------------


def normalize_cookie_list(value: Any) -> list[str]:
    return value if isinstance(value, list) else [str(value)]


def extract_cookie_cases(
    sources: dict[str, bytes],
) -> tuple[list[dict[str, Any]], dict[str, dict[str, Any]]]:
    """Extract all WPT cookie test cases and per-source stats."""
    cases: list[dict[str, Any]] = []
    stats: dict[str, dict[str, Any]] = {}

    def record(
        source_rel: str,
        items: list[dict[str, Any]],
        excluded: dict[str, int] | None = None,
    ) -> None:
        excluded_map = dict(excluded or {})
        cases.extend(items)
        stats[source_rel] = {
            "selected_cases": len(items),
            "excluded_cases": sum(excluded_map.values()),
            "exclusion_reasons": excluded_map,
        }

    def add_http_cookie_test(
        out: list[dict[str, Any]],
        source_rel: str,
        name: str,
        cookies: list[str],
        expected: str,
        *,
        origin: str = "http://example.org",
        page_path: str,
        default_path: bool = True,
        http_api: bool = True,
        same_site: bool = True,
        top_level_site: str | None = None,
        set_url: str | None = None,
        read_url: str | None = None,
    ) -> None:
        if set_url is None:
            set_url = (
                f"{origin}/cookies/resources/cookie.py" if http_api else f"{origin}{page_path}"
            )
        if read_url is None:
            if http_api and default_path:
                read_url = f"{origin}/cookies/resources/echo-cookie.html"
            else:
                read_url = f"{origin}{page_path}"
        out.append(
            {
                "source": source_rel,
                "name": name,
                "set_url": set_url,
                "read_url": read_url,
                "cookies": cookies,
                "expected": expected,
                "http_api": http_api,
                "same_site": same_site,
                "top_level_site": top_level_site,
            }
        )

    # 1. cookies/attributes/expires.html (HTTP + DOM + non-ASCII DOM case)
    rel = "cookies/attributes/expires.html"
    src = sources[rel].decode("utf-8")
    out: list[dict[str, Any]] = []
    for entry in extract_js_var(src, "expiresTests"):
        cookies = normalize_cookie_list(entry["cookie"])
        add_http_cookie_test(
            out,
            rel,
            entry["name"] + " via HTTP headers",
            cookies,
            entry["expected"],
            page_path="/cookies/attributes/expires.html",
            http_api=True,
        )
        add_http_cookie_test(
            out,
            rel,
            entry["name"] + " via document.cookie",
            cookies,
            entry["expected"],
            page_path="/cookies/attributes/expires.html",
            http_api=False,
        )
    # Extra domCookieTest call at bottom of expires.html
    dom_match = re.search(r'domCookieTest\s*\(\s*("[\s\S]+?)\s*\)\s*;', src)
    if not dom_match:
        raise ValueError(f"{rel}: missing trailing domCookieTest")
    dom_args = JsParser("[" + dom_match.group(1) + "]").parse_expr()
    add_http_cookie_test(
        out,
        rel,
        dom_args[2],
        normalize_cookie_list(dom_args[0]),
        dom_args[1],
        page_path="/cookies/attributes/expires.html",
        http_api=False,
    )
    record(rel, out)

    # 2. cookies/attributes/max-age.html
    rel = "cookies/attributes/max-age.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "maxAgeTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/attributes/max-age.html",
        )
    record(rel, out)

    # 3. cookies/attributes/invalid.html
    rel = "cookies/attributes/invalid.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "invalidAttributeTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/attributes/invalid.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out)

    # 4. cookies/attributes/path.html
    rel = "cookies/attributes/path.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "pathTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/attributes/path.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out)

    # 5. cookies/attributes/path-redirect.html
    rel = "cookies/attributes/path-redirect.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "pathRedirectTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/attributes/path-redirect.html",
            set_url="http://example.org/cookies/resources/cookie.py",
            read_url="http://example.org" + entry["location"],
        )
    record(rel, out)

    # 6. cookies/attributes/resources/domain-child.sub.html
    rel = "cookies/attributes/resources/domain-child.sub.html"
    src = sources[rel].decode("utf-8")
    domain_env = {
        "port": "8000",
        "host": "example.org",
        "wwwHost": "www.example.org",
        "www1Host": "www1.example.org",
        "www2wwwHost": "www2.www.example.org",
        "getTLD": get_tld,
        "makeBizarre": make_bizarre,
        "changeTLD": change_tld,
    }
    out = []
    for entry in extract_js_var(src, "domainTests", domain_env):
        cookies = [f"{c}; path=/cookies/attributes" for c in normalize_cookie_list(entry["cookie"])]
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            cookies,
            entry["expected"],
            origin="http://www.example.org:8000",
            page_path="/cookies/attributes/resources/domain-child.sub.html",
            set_url="http://www.example.org:8000/cookies/resources/cookie.py",
            read_url=entry["location"],
        )
    record(rel, out)

    # 7. cookies/attributes/secure.https.html
    rel = "cookies/attributes/secure.https.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "secureTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            origin="https://example.org",
            page_path="/cookies/attributes/secure.https.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out)

    # 8. cookies/attributes/resources/secure-non-secure-child.html
    rel = "cookies/attributes/resources/secure-non-secure-child.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "secureNonSecureTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            origin="http://example.org",
            page_path="/cookies/attributes/resources/secure-non-secure-child.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out)

    # 9. cookies/name/name.html
    rel = "cookies/name/name.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(src, "nameTests"):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/name/name.html",
            default_path=entry.get("defaultPath", True),
        )
    loop_match = re.search(r"for\s*\(\s*const\s+name\s+of\s*(\[[\s\S]*?\])\s*\)", src)
    if not loop_match:
        raise ValueError(f"{rel}: missing punctuation name loop")
    for ch_name in JsParser(loop_match.group(1)).parse_expr():
        header = f"{ch_name}=test"
        add_http_cookie_test(
            out,
            rel,
            f"Name is set as expected for {header}",
            [header],
            header,
            page_path="/cookies/name/name.html",
        )
    record(rel, out)

    # 10. cookies/name/name-ctl.html (DOM CTL cases for all 33 CTL codes)
    rel = "cookies/name/name-ctl.html"
    src = sources[rel].decode("utf-8")
    if "getCtlCharacters()" not in src:
        raise ValueError(f"{rel}: expected getCtlCharacters()")
    out = []
    ctl_codes = list(range(0x20)) + [0x7F]
    for code in ctl_codes:
        cookie = f"test{code}{chr(code)}name={code}"
        expected = cookie if code == 0x09 else ""
        add_http_cookie_test(
            out,
            rel,
            f"Cookie with %x{code:x} in name is {'accepted' if code == 0x09 else 'rejected'} (DOM).",
            [cookie],
            expected,
            page_path="/cookies/name/name-ctl.html",
            http_api=False,
        )
    # HTTP loop: non-framing CTLs (all except NUL/LF/CR which are HTTP/1.1 framing errors)
    excluded_http_ctl = 0
    for code in ctl_codes:
        if code in (0x00, 0x0A, 0x0D):
            excluded_http_ctl += 1
            continue
        cookie = f"test{code}{chr(code)}name={code}"
        expected = cookie if code == 0x09 else ""
        add_http_cookie_test(
            out,
            rel,
            f"Cookie with %x{code:x} in name is {'accepted' if code == 0x09 else 'rejected'} (HTTP).",
            [cookie],
            expected,
            page_path="/cookies/name/name-ctl.html",
            http_api=True,
        )
    record(
        rel,
        out,
        {
            "http-header-framing-ctl-nul-cr-lf": excluded_http_ctl,
        },
    )

    # 11. cookies/value/value.html
    rel = "cookies/value/value.html"
    src = sources[rel].decode("utf-8")
    out = []
    excluded_val: dict[str, int] = {}
    for entry in extract_js_var(src, "valueTests"):
        cookies = normalize_cookie_list(entry["cookie"])
        if any("\n" in c for c in cookies):
            excluded_val["http-header-line-split-on-raw-lf"] = (
                excluded_val.get("http-header-line-split-on-raw-lf", 0) + 1
            )
            continue
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            cookies,
            entry["expected"],
            page_path="/cookies/value/value.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out, excluded_val)

    # 12. cookies/value/value-ctl.html
    rel = "cookies/value/value-ctl.html"
    src = sources[rel].decode("utf-8")
    if "getCtlCharacters()" not in src:
        raise ValueError(f"{rel}: expected getCtlCharacters()")
    out = []
    for code in ctl_codes:
        cookie = f"test={code}{chr(code)}value"
        expected = cookie if code == 0x09 else ""
        add_http_cookie_test(
            out,
            rel,
            f"Cookie with %x{code:x} in value is {'accepted' if code == 0x09 else 'rejected'} (DOM).",
            [cookie],
            expected,
            page_path="/cookies/value/value-ctl.html",
            http_api=False,
        )
    excluded_http_val_ctl = 0
    for code in ctl_codes:
        if code in (0x00, 0x0A, 0x0D):
            excluded_http_val_ctl += 1
            continue
        cookie = f"test={code}{chr(code)}value"
        expected = cookie if code == 0x09 else ""
        add_http_cookie_test(
            out,
            rel,
            f"Cookie with %x{code:x} in value is {'accepted' if code == 0x09 else 'rejected'} (HTTP).",
            [cookie],
            expected,
            page_path="/cookies/value/value-ctl.html",
            http_api=True,
        )
    record(
        rel,
        out,
        {
            "http-header-framing-ctl-nul-cr-lf": excluded_http_val_ctl,
        },
    )

    # 13. cookies/attributes/attributes-ctl.sub.html
    rel = "cookies/attributes/attributes-ctl.sub.html"
    src = sources[rel].decode("utf-8")
    if "controlCharacterAttributeTests" not in src:
        raise ValueError(f"{rel}: missing controlCharacterAttributeTests")
    out = []
    host = "example.org"
    attr_path = "/cookies/attributes"
    for code in ctl_codes:
        ch = chr(code)
        templates = [
            (
                f"test{code}domain=t; Domain=test{ch}.co; Domain={host};",
                f"Cookie with %x{code:x} in Domain attribute value is handled correctly.",
            ),
            (
                f"test{code}domain2=t; Domain={host}{ch};",
                f"Cookie with %x{code:x} after Domain attribute value is handled correctly.",
            ),
            (
                f"test{code}path=t; Path=/te{ch}st; Path={attr_path}",
                f"Cookie with %x{code:x} in Path attribute value is handled correctly.",
            ),
            (
                f"test{code}path2=t; Path={attr_path}{ch};",
                f"Cookie with %x{code:x} after Path attribute value is handled correctly.",
            ),
            (
                f"test{code}maxage=t; Max-Age=10{ch}00; Max-Age=1000;",
                f"Cookie with %x{code:x} in Max-Age attribute value is handled correctly.",
            ),
            (
                f"test{code}maxage2=t; Max-Age=1000{ch};",
                f"Cookie with %x{code:x} after Max-Age attribute value is handled correctly.",
            ),
            (
                f"test{code}expires=t; Expires=Fri, 01 Jan 20{ch}38 00:00:00 GMT; "
                "Expires=Fri, 01 Jan 2038 00:00:00 GMT;",
                f"Cookie with %x{code:x} in Expires attribute value is handled correctly.",
            ),
            (
                f"test{code}expires2=t; Expires=Fri, 01 Jan 2038 00:00:00 GMT{ch};",
                f"Cookie with %x{code:x} after Expires attribute value is handled correctly.",
            ),
            (
                f"test{code}secure=t; Sec{ch}ure;",
                f"Cookie with %x{code:x} in Secure attribute is handled correctly.",
            ),
            (
                f"test{code}secure2=t; Secure{ch};",
                f"Cookie with %x{code:x} after Secure attribute is handled correctly.",
            ),
            (
                f"test{code}httponly=t; Http{ch}Only;",
                f"Cookie with %x{code:x} in HttpOnly attribute is handled correctly.",
            ),
            (
                f"test{code}samesite=t; SameSite=La{ch}x; SameSite=Lax;",
                f"Cookie with %x{code:x} in SameSite attribute value is handled correctly.",
            ),
            (
                f"test{code}samesite2=t; SameSite=Lax{ch};",
                f"Cookie with %x{code:x} after SameSite attribute value is handled correctly.",
            ),
        ]
        for cookie_str, desc in templates:
            expected = cookie_str.split(";")[0] if code == 0x09 else ""
            add_http_cookie_test(
                out,
                rel,
                desc,
                [cookie_str],
                expected,
                page_path="/cookies/attributes/attributes-ctl.sub.html",
                http_api=False,
            )
    record(rel, out)

    # 14. cookies/ordering/resources/ordering-child.sub.html
    rel = "cookies/ordering/resources/ordering-child.sub.html"
    src = sources[rel].decode("utf-8")
    out = []
    for entry in extract_js_var(
        src, "orderingTests", {"host": "example.org", "wwwHost": "www.example.org"}
    ):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            origin="http://www.example.org",
            page_path="/cookies/ordering/resources/ordering-child.sub.html",
            set_url="http://www.example.org/cookies/resources/cookie.py",
            read_url="http://www.example.org" + entry["location"],
        )
    record(rel, out)

    # 15. cookies/size/name-and-value.html
    rel = "cookies/size/name-and-value.html"
    src = sources[rel].decode("utf-8")
    out = []
    size_env = {"cookieStringWithNameAndValueLengths": cookie_string_with_lengths}
    for entry in extract_js_var(src, "nameAndValueSizeTests", size_env):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            page_path="/cookies/size/name-and-value.html",
        )
    record(rel, out)

    # 16. cookies/size/attributes.www.sub.html
    rel = "cookies/size/attributes.www.sub.html"
    src = sources[rel].decode("utf-8")
    out = []
    attr_size_env = {
        "host": "example.org",
        "cookieStringWithNameAndValueLengths": cookie_string_with_lengths,
    }
    for entry in extract_js_var(src, "attrSizeTests", attr_size_env):
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            normalize_cookie_list(entry["cookie"]),
            entry["expected"],
            origin="http://www.example.org",
            page_path="/cookies/size/attributes.www.sub.html",
            default_path=entry.get("defaultPath", True),
        )
    record(rel, out)

    # 17-20. cookies/prefix/{__secure,__host}.header{,.https}.html
    for rel, secure_origin in [
        ("cookies/prefix/__secure.header.https.html", True),
        ("cookies/prefix/__secure.header.html", False),
        ("cookies/prefix/__host.header.https.html", True),
        ("cookies/prefix/__host.header.html", False),
    ]:
        src = sources[rel].decode("utf-8")
        out = []
        origin = "https://example.org" if secure_origin else "http://example.org"
        cross_origin = "https://other.test"
        # Extract the extraParams loop if present (balanced braces, since calls inside end with `});`)
        loop_header = re.search(
            r"(\[[^\]]+\])\.forEach\s*\(\s*extraParams\s*=>\s*\{",
            src,
        )
        call_blocks: list[tuple[str, list[str]]] = []
        if loop_header:
            array_src = loop_header.group(1).replace("document.location.hostname", '"example.org"')
            extra_values = JsParser(array_src).parse_expr()
            body_start = loop_header.end()
            depth = 1
            pos = body_start
            while pos < len(src) and depth > 0:
                ch = src[pos]
                if ch == "{":
                    depth += 1
                elif ch == "}":
                    depth -= 1
                pos += 1
            if depth != 0:
                raise ValueError(f"{rel}: unterminated forEach block")
            body_end = pos - 1
            call_blocks.append((src[body_start:body_end], extra_values))
            call_blocks.append((src[pos:], [""]))
        else:
            call_blocks.append((src, [""]))

        for block, extras in call_blocks:
            for extra in extras:
                for call_match in re.finditer(
                    r"set_prefixed_cookie_via_http_test\s*\(\s*(\{[\s\S]*?\})\s*\)\s*;",
                    block,
                ):
                    obj_src = call_match.group(1)
                    obj_src = obj_src.replace("self.origin", f'"{origin}"')
                    obj_src = obj_src.replace("document.location.hostname", '"example.org"')
                    obj_src = obj_src.replace("SECURE_CROSS_SITE_ORIGIN", f'"{cross_origin}"')
                    obj_src = obj_src.replace("CROSS_SITE_HOST", '"other.test"')
                    entry = JsParser(obj_src, {"extraParams": extra}).parse_expr()
                    req_origin = entry["origin"]
                    is_same_site = req_origin == origin
                    cookie_name = f"{entry['prefix']}prefixtestcookie"
                    cookie_line = f"{cookie_name}=1; {entry['params']}"
                    expected = f"{cookie_name}=1" if entry["shouldExistViaHTTP"] else ""
                    add_http_cookie_test(
                        out,
                        rel,
                        entry["title"],
                        [cookie_line],
                        expected,
                        origin=req_origin,
                        page_path="/cookies/resources/list.py",
                        set_url=f"{req_origin}/cookies/resources/set.py",
                        read_url=f"{req_origin}/cookies/resources/list.py",
                        http_api=True,
                        same_site=is_same_site,
                        top_level_site=None,
                    )
        record(rel, out)

    # 21. cookies/prefix/__host.explicit-path.https.window.js
    rel = "cookies/prefix/__host.explicit-path.https.window.js"
    src = sources[rel].decode("utf-8")
    out = []
    for call_match in re.finditer(
        r"^rootDocumentTest\s*\(\s*(\{[\s\S]*?\})\s*\)\s*;", src, re.MULTILINE
    ):
        entry = JsParser(call_match.group(1)).parse_expr()
        cname = f"__Host-explicit-path-{entry['suffix']}"
        cookie_line = f"{cname}=1; {entry['attributes']}"
        expected = f"{cname}=1" if entry["stored"] else ""
        add_http_cookie_test(
            out,
            rel,
            entry["name"],
            [cookie_line],
            expected,
            origin="https://example.org",
            page_path="/",
            set_url="https://example.org/",
            read_url="https://example.org/",
            http_api=False,
        )
    record(rel, out)

    # 22-23. cookies/resources/setSameSiteMultiAttribute.py + multiple-samesite-attributes.https.html
    rel_py = "cookies/resources/setSameSiteMultiAttribute.py"
    rel_html = "cookies/samesite/multiple-samesite-attributes.https.html"
    py_src = sources[rel_py].decode("utf-8")
    html_src = sources[rel_html].decode("utf-8")
    if "samesite_unsupported_none" not in html_src:
        raise ValueError(f"{rel_html}: unexpected contents")
    # Extract the 10 documented Set-Cookie templates from setSameSiteMultiAttribute.py docstring
    multi_headers = re.findall(r"`(samesite_[^`]+)`", py_src)
    if len(multi_headers) != 10:
        raise ValueError(f"{rel_py}: expected 10 multi-attribute SameSite headers, found {len(multi_headers)}")
    cookies_multi = [h.replace("{value}", "v1") for h in multi_headers]
    # Expected cookies on same-site vs cross-site subresource (matching multiple-samesite-attributes.https.html)
    expected_same_site = "; ".join(f"{h.split('=')[0]}=v1" for h in multi_headers)
    expected_cross_site = "samesite_unsupported_none=v1; samesite_lax_none=v1"
    out_py: list[dict[str, Any]] = []
    add_http_cookie_test(
        out_py,
        rel_py,
        "Multiple SameSite attributes: all 10 cookies sent on same-site request",
        cookies_multi,
        expected_same_site,
        origin="https://example.org",
        page_path="/",
        set_url="https://example.org/",
        read_url="https://example.org/",
        http_api=True,
        same_site=True,
    )
    record(rel_py, out_py)

    out_html: list[dict[str, Any]] = []
    # Cross-site read check: set in same-site, read in cross-site subresource
    # (represented via same_site=False on read; runner sets cookies first-party when same_site=False & multi_samesite)
    # Better: encode each of the 10 individual cookies' cross-site behavior explicitly in a dedicated SameSite table
    # AND keep the full combined verification.
    for h in multi_headers:
        cname = h.split("=")[0]
        is_none = cname in ("samesite_unsupported_none", "samesite_lax_none")
        add_http_cookie_test(
            out_html,
            rel_html,
            f"Multiple SameSite attributes ({cname}) cross-site subresource",
            [h.replace("{value}", "v1")],
            f"{cname}=v1" if is_none else "",
            origin="https://example.org",
            page_path="/",
            set_url="https://example.org/",
            read_url="https://example.org/",
            http_api=True,
            same_site=False,
        )
    record(rel_html, out_html)

    # 24-25. Partitioned cookies (CHIPS) SameSite cases
    rel_top = "cookies/partitioned-cookies/partitioned-cookies-samesite-attribute.https.html"
    src_top = sources[rel_top].decode("utf-8")
    out_top: list[dict[str, Any]] = []
    for match in re.finditer(r'document\.cookie\s*=\s*"([^"]+)"\s*;', src_top):
        line = match.group(1)
        pair = line.split(";")[0]
        add_http_cookie_test(
            out_top,
            rel_top,
            f"Top-level partitioned cookie: {line}",
            [line],
            pair,
            origin="https://example.org",
            page_path="/",
            set_url="https://example.org/",
            read_url="https://example.org/",
            http_api=False,
            same_site=True,
            top_level_site="https://example.org",
        )
    record(rel_top, out_top)

    rel_emb = "cookies/partitioned-cookies/resources/partitioned-cookies-samesite-attributes-embed.html"
    src_emb = sources[rel_emb].decode("utf-8")
    out_emb: list[dict[str, Any]] = []
    for match in re.finditer(r'document\.cookie\s*=\s*"([^"]+)"\s*;', src_emb):
        line = match.group(1)
        pair = line.split(";")[0]
        expected = pair if "SameSite=None" in line else ""
        add_http_cookie_test(
            out_emb,
            rel_emb,
            f"Cross-site embed partitioned cookie: {line}",
            [line],
            expected,
            origin="https://other.test",
            page_path="/",
            set_url="https://other.test/",
            read_url="https://other.test/",
            http_api=False,
            same_site=False,
            top_level_site="https://example.org",
        )
    record(rel_emb, out_emb)

    return cases, stats


# ---------------------------------------------------------------------------
# HTTP cache case extraction
# ---------------------------------------------------------------------------


def expand_http_cache_test(test: dict[str, Any]) -> dict[str, Any]:
    requests = []
    for raw in test["requests"]:
        req = dict(raw)
        template_name = req.get("template")
        if template_name:
            template = HTTP_CACHE_TEMPLATES[template_name]
            for key, value in template.items():
                if key not in req:
                    req[key] = value
        requests.append(req)
    return {
        "name": test["name"],
        "check_count": bool(test.get("check_count", False)),
        "requests": requests,
    }


def extract_http_cache_cases(
    sources: dict[str, bytes],
) -> tuple[list[dict[str, Any]], dict[str, dict[str, Any]]]:
    cases: list[dict[str, Any]] = []
    stats: dict[str, dict[str, Any]] = {}
    env = {"http_content": deterministic_http_content}

    for rel, _upstream in HTTP_CACHE_SOURCES:
        src = sources[rel].decode("utf-8")
        raw_tests = list(extract_js_var(src, "tests", env))

        # heuristic.any.js and status.any.js also append generated status tests via .forEach(check_status)
        if rel == "http-cache/heuristic.any.js":
            for match in re.finditer(
                r"^(\[\s*\n\s*\[[\s\S]*?^\])\.forEach\s*\(\s*check_status\s*\)",
                src,
                re.MULTILINE,
            ):
                for row in JsParser(match.group(1), env).parse_expr():
                    succeed, code, phrase = row[0], row[1], row[2]
                    body = row[3] if len(row) > 3 else deterministic_http_content(code)
                    expected_type = "cached" if succeed else "not_cached"
                    desired = "reuses" if succeed else "does not use"
                    raw_tests.append(
                        {
                            "name": f"HTTP cache {desired} a {code} {phrase} response with Last-Modified based upon heuristic freshness",
                            "requests": [
                                {
                                    "response_status": [code, phrase],
                                    "response_headers": [["Last-Modified", -300]],
                                    "response_body": body,
                                },
                                {
                                    "expected_type": expected_type,
                                    "response_status": [code, phrase],
                                    "response_body": body,
                                },
                            ],
                        }
                    )
        elif rel == "http-cache/status.any.js":
            for match in re.finditer(
                r"^(\[\s*\n\s*\[[\s\S]*?^\])\.forEach\s*\(\s*check_status\s*\)",
                src,
                re.MULTILINE,
            ):
                for row in JsParser(match.group(1), env).parse_expr():
                    code, phrase = row[0], row[1]
                    body = ("" if row[2] is None else row[2]) if len(row) > 2 else deterministic_http_content(code)
                    raw_tests.append(
                        {
                            "name": f"HTTP cache goes to the network if it has a stale {code} response",
                            "requests": [
                                {
                                    "template": "stale",
                                    "response_status": [code, phrase],
                                    "response_body": body,
                                },
                                {
                                    "expected_type": "not_cached",
                                    "response_status": [code, phrase],
                                    "response_body": body,
                                },
                            ],
                        }
                    )
                    raw_tests.append(
                        {
                            "name": f"HTTP cache avoids going to the network if it has a fresh {code} response",
                            "requests": [
                                {
                                    "template": "fresh",
                                    "response_status": [code, phrase],
                                    "response_body": body,
                                },
                                {
                                    "expected_type": "cached",
                                    "response_status": [code, phrase],
                                    "response_body": body,
                                },
                            ],
                        }
                    )

        expanded = []
        for test in raw_tests:
            item = expand_http_cache_test(test)
            item["source"] = rel
            expanded.append(item)
        cases.extend(expanded)
        stats[rel] = {
            "selected_cases": len(expanded),
            "excluded_cases": 0,
            "exclusion_reasons": {},
        }

    return cases, stats


# ---------------------------------------------------------------------------
# Rust code generation
# ---------------------------------------------------------------------------


def rust_str(value: str) -> str:
    out: list[str] = []
    for ch in value:
        if ch in '"\\':
            out.append("\\" + ch)
        elif " " <= ch <= "~":
            out.append(ch)
        else:
            out.append(f"\\u{{{ord(ch):x}}}")
    return '"' + "".join(out) + '"'


def rust_opt_str(value: str | None) -> str:
    return "None" if value is None else f"Some({rust_str(value)})"


def rust_opt_u16(value: int | None) -> str:
    return "None" if value is None else f"Some({value})"


def render_cookie_cases(cases: list[dict[str, Any]]) -> bytes:
    lines = [
        f"// Generated by tools/import_wpt_protocol_fixtures.py from web-platform-tests/wpt {WPT_REVISION}.",
        "// Do not edit. WPT is BSD-3-Clause; see WPT-LICENSE.md.",
        "",
        "#[derive(Clone, Copy, Debug)]",
        "pub struct WptCookieCase {",
        "    pub source: &'static str,",
        "    pub name: &'static str,",
        "    pub set_url: &'static str,",
        "    pub read_url: &'static str,",
        "    pub cookies: &'static [&'static str],",
        "    pub expected: &'static str,",
        "    pub http_api: bool,",
        "    pub same_site: bool,",
        "    pub top_level_site: Option<&'static str>,",
        "}",
        "",
        "pub const COOKIE_CASES: &[WptCookieCase] = &[",
    ]
    for c in cases:
        cookies_lit = ", ".join(rust_str(item) for item in c["cookies"])
        lines.append("    WptCookieCase {")
        lines.append(f"        source: {rust_str(c['source'])},")
        lines.append(f"        name: {rust_str(c['name'])},")
        lines.append(f"        set_url: {rust_str(c['set_url'])},")
        lines.append(f"        read_url: {rust_str(c['read_url'])},")
        lines.append(f"        cookies: &[{cookies_lit}],")
        lines.append(f"        expected: {rust_str(c['expected'])},")
        lines.append(f"        http_api: {'true' if c['http_api'] else 'false'},")
        lines.append(f"        same_site: {'true' if c['same_site'] else 'false'},")
        lines.append(f"        top_level_site: {rust_opt_str(c['top_level_site'])},")
        lines.append("    },")
    lines.append("];")
    lines.append("")
    return "\n".join(lines).encode("utf-8")


def render_cache_header(header: list[Any]) -> str:
    name = str(header[0])
    value = header[1]
    if isinstance(value, int) and not isinstance(value, bool):
        return f"({rust_str(name)}, CacheHeaderValue::DateDelta({value}))"
    return f"({rust_str(name)}, CacheHeaderValue::Literal({rust_str(str(value))}))"


def render_http_cache_cases(cases: list[dict[str, Any]]) -> bytes:
    lines = [
        f"// Generated by tools/import_wpt_protocol_fixtures.py from web-platform-tests/wpt {WPT_REVISION}.",
        "// Do not edit. WPT is BSD-3-Clause; see WPT-LICENSE.md.",
        "",
        "#[derive(Clone, Copy, Debug)]",
        "pub enum CacheHeaderValue {",
        "    Literal(&'static str),",
        "    DateDelta(i64),",
        "}",
        "",
        "#[derive(Clone, Copy, Debug)]",
        "pub struct WptCacheStep {",
        "    pub method: &'static str,",
        "    pub query_arg: Option<&'static str>,",
        "    pub request_headers: &'static [(&'static str, &'static str)],",
        "    pub request_body: Option<&'static str>,",
        "    pub response_status: u16,",
        "    pub response_headers: &'static [(&'static str, CacheHeaderValue)],",
        "    pub response_body: Option<&'static str>,",
        "    pub expected_type: Option<&'static str>,",
        "    pub expected_status: Option<u16>,",
        "    pub expected_response_headers: &'static [(&'static str, &'static str)],",
        "    pub expected_response_text: Option<&'static str>,",
        "    pub has_expected_response_text: bool,",
        "    pub pause_after: bool,",
        "    pub skip: bool,",
        "}",
        "",
        "#[derive(Clone, Copy, Debug)]",
        "pub struct WptCacheCase {",
        "    pub source: &'static str,",
        "    pub name: &'static str,",
        "    pub check_count: bool,",
        "    pub steps: &'static [WptCacheStep],",
        "}",
        "",
        "pub const HTTP_CACHE_CASES: &[WptCacheCase] = &[",
    ]
    for case in cases:
        lines.append("    WptCacheCase {")
        lines.append(f"        source: {rust_str(case['source'])},")
        lines.append(f"        name: {rust_str(case['name'])},")
        lines.append(f"        check_count: {'true' if case['check_count'] else 'false'},")
        lines.append("        steps: &[")
        for step in case["requests"]:
            method = str(step.get("request_method", "GET"))
            query_arg = step.get("query_arg")
            req_headers = ", ".join(
                f"({rust_str(str(h[0]))}, {rust_str(str(h[1]))})"
                for h in step.get("request_headers", [])
            )
            req_body = step.get("request_body")
            resp_status = int(step["response_status"][0]) if "response_status" in step else 200
            resp_headers = ", ".join(
                render_cache_header(h) for h in step.get("response_headers", [])
            )
            resp_body = step.get("response_body")
            if resp_body is not None:
                resp_body = str(resp_body)
            expected_type = step.get("expected_type")
            expected_status = step.get("expected_status")
            exp_headers = ", ".join(
                f"({rust_str(str(h[0]))}, {rust_str(str(h[1]))})"
                for h in step.get("expected_response_headers", [])
            )
            has_exp_text = "expected_response_text" in step
            exp_text = step.get("expected_response_text")
            if exp_text is not None:
                exp_text = str(exp_text)
            pause_after = bool(step.get("pause_after", False))
            skip = bool(step.get("skip", False))
            lines.append("            WptCacheStep {")
            lines.append(f"                method: {rust_str(method)},")
            lines.append(f"                query_arg: {rust_opt_str(query_arg)},")
            lines.append(f"                request_headers: &[{req_headers}],")
            lines.append(f"                request_body: {rust_opt_str(req_body)},")
            lines.append(f"                response_status: {resp_status},")
            lines.append(f"                response_headers: &[{resp_headers}],")
            lines.append(f"                response_body: {rust_opt_str(resp_body)},")
            lines.append(f"                expected_type: {rust_opt_str(expected_type)},")
            lines.append(f"                expected_status: {rust_opt_u16(expected_status)},")
            lines.append(f"                expected_response_headers: &[{exp_headers}],")
            lines.append(f"                expected_response_text: {rust_opt_str(exp_text)},")
            lines.append(
                f"                has_expected_response_text: {'true' if has_exp_text else 'false'},"
            )
            lines.append(f"                pause_after: {'true' if pause_after else 'false'},")
            lines.append(f"                skip: {'true' if skip else 'false'},")
            lines.append("            },")
        lines.append("        ],")
        lines.append("    },")
    lines.append("];")
    lines.append("")
    return "\n".join(lines).encode("utf-8")


# ---------------------------------------------------------------------------
# Sync, verify, and generate
# ---------------------------------------------------------------------------


def sync_from_wpt(wpt_dir: Path) -> None:
    for local_rel, upstream_rel in COOKIE_SOURCES + HTTP_CACHE_SOURCES:
        src = wpt_dir / upstream_rel
        if not src.is_file():
            raise SystemExit(f"missing upstream WPT file: {src}")
        dst = WPT_ROOT / local_rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(src.read_bytes())


def load_vendored_sources(
    manifest_digests: dict[str, str] | None = None,
) -> dict[str, bytes]:
    loaded: dict[str, bytes] = {}
    for local_rel, _upstream_rel in COOKIE_SOURCES + HTTP_CACHE_SOURCES:
        path = WPT_ROOT / local_rel
        if not path.is_file():
            raise SystemExit(f"missing vendored WPT file: {path}")
        data = path.read_bytes()
        if manifest_digests is not None:
            expected = manifest_digests.get(f"crates/rustic-net/tests/fixtures/wpt/{local_rel}")
            if expected is not None and hashlib.sha256(data).hexdigest() != expected:
                raise SystemExit(f"{path}: digest differs from pinned protocol_manifest.json")
        loaded[local_rel] = data
    return loaded


def generate(verify_against_manifest: bool = False) -> tuple[bytes, bytes, bytes]:
    manifest_digests: dict[str, str] | None = None
    manifest_path = FIXTURES / "protocol_manifest.json"
    if verify_against_manifest and manifest_path.is_file():
        existing = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest_digests = {s["path"]: s["sha256"] for s in existing.get("sources", [])}
    sources = load_vendored_sources(manifest_digests)
    cookie_cases, cookie_stats = extract_cookie_cases(sources)
    cache_cases, cache_stats = extract_http_cache_cases(sources)
    cookie_rs = render_cookie_cases(cookie_cases)
    cache_rs = render_http_cache_cases(cache_cases)

    source_entries = []
    for local_rel, upstream_rel in COOKIE_SOURCES:
        stat = cookie_stats[local_rel]
        source_entries.append(
            {
                "group": "cookies",
                "path": f"crates/rustic-net/tests/fixtures/wpt/{local_rel}",
                "upstream_path": upstream_rel,
                "sha256": hashlib.sha256(sources[local_rel]).hexdigest(),
                "selected_cases": stat["selected_cases"],
                "excluded_cases": stat["excluded_cases"],
                "exclusion_reasons": stat["exclusion_reasons"],
            }
        )
    for local_rel, upstream_rel in HTTP_CACHE_SOURCES:
        stat = cache_stats[local_rel]
        source_entries.append(
            {
                "group": "http-cache",
                "path": f"crates/rustic-net/tests/fixtures/wpt/{local_rel}",
                "upstream_path": upstream_rel,
                "sha256": hashlib.sha256(sources[local_rel]).hexdigest(),
                "selected_cases": stat["selected_cases"],
                "excluded_cases": stat["excluded_cases"],
                "exclusion_reasons": stat["exclusion_reasons"],
            }
        )

    manifest = {
        "upstream_repository": "web-platform-tests/wpt",
        "upstream_revision": WPT_REVISION,
        "license": "BSD-3-Clause; WPT-LICENSE.md",
        "generator": "tools/import_wpt_protocol_fixtures.py",
        "notes": (
            "At this pinned WPT revision, upstream cookies/http-state test files were "
            "ported into cookies/{attributes,name,value,ordering,size}/; all ported "
            "suites plus prefix, SameSite, and partitioned-cookie suites are vendored."
        ),
        "sources": source_entries,
        "excluded_upstream_files": EXCLUDED_UPSTREAM_FILES,
        "cases": {
            "COOKIE_CASES": len(cookie_cases),
            "HTTP_CACHE_CASES": len(cache_cases),
            "excluded_cookie_cases": sum(s["excluded_cases"] for s in cookie_stats.values()),
            "excluded_http_cache_cases": sum(s["excluded_cases"] for s in cache_stats.values()),
        },
        "outputs": {
            "crates/rustic-net/tests/fixtures/cookie_cases.rs": hashlib.sha256(
                cookie_rs
            ).hexdigest(),
            "crates/rustic-net/tests/fixtures/http_cache_cases.rs": hashlib.sha256(
                cache_rs
            ).hexdigest(),
        },
    }
    return cookie_rs, cache_rs, (json.dumps(manifest, indent=2) + "\n").encode("utf-8")


MANIFEST = FIXTURES / "protocol_manifest.json"


def check() -> None:
    if not (FIXTURES / "WPT-LICENSE.md").is_file():
        raise ValueError("missing upstream WPT-LICENSE.md")
    if not MANIFEST.is_file():
        raise ValueError(f"missing {MANIFEST.relative_to(ROOT)}")
    manifest_data = json.loads(MANIFEST.read_text(encoding="utf-8"))
    rev = manifest_data.get("upstream_revision", "")
    if not re.fullmatch(r"[0-9a-f]{40}", rev) or rev != WPT_REVISION:
        raise ValueError("upstream_revision must be the pinned 40-char commit SHA")
    cookie_rs, cache_rs, manifest = generate(verify_against_manifest=True)
    outputs = {
        FIXTURES / "cookie_cases.rs": cookie_rs,
        FIXTURES / "http_cache_cases.rs": cache_rs,
        MANIFEST: manifest,
    }
    stale = [
        str(path.relative_to(ROOT))
        for path, data in outputs.items()
        if not path.exists() or path.read_bytes() != data
    ]
    if stale:
        raise ValueError(
            f"stale protocol fixtures ({', '.join(stale)}); rerun tools/import_wpt_protocol_fixtures.py"
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--check", action="store_true", help="fail if outputs differ")
    parser.add_argument(
        "--wpt-dir",
        type=Path,
        default=None,
        help="copy pinned upstream WPT files from this checkout before generating",
    )
    args = parser.parse_args(argv)
    if args.wpt_dir is not None:
        if args.check:
            raise SystemExit("--wpt-dir cannot be combined with --check")
        sync_from_wpt(args.wpt_dir)
    if args.check:
        try:
            check()
        except (ValueError, SystemExit) as exc:
            print(str(exc), file=sys.stderr)
            return 1
        return 0
    cookie_rs, cache_rs, manifest = generate(verify_against_manifest=False)
    outputs = {
        FIXTURES / "cookie_cases.rs": cookie_rs,
        FIXTURES / "http_cache_cases.rs": cache_rs,
        MANIFEST: manifest,
    }
    for path, data in outputs.items():
        path.write_bytes(data)
    return 0


if __name__ == "__main__":
    sys.exit(main())
