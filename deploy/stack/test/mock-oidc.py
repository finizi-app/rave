#!/usr/bin/env python3
"""Tiny test-only OpenID Connect provider for deploy/stack/test.sh.

It signs RS256 ID tokens with the same throwaway test key the Rust tests use.
The authorization code is the nonce, so no browser round trip is needed.
"""
import base64
import hashlib
import json
import os
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ISSUER = os.environ.get("ISSUER", "http://mock-oidc:8080")
# Throwaway RSA key (2048-bit) from backend/src/auth/oidc.rs tests.
N = int(
    "b8ed9b5df69fd2f9baf7400fb1fb038084cf01d224431afac37fa3bb455ec1dd"
    "8d61220378c1da3e0df1a79bd102220383acf6cad676d1cc9219aa8fe6799834"
    "3a20e57944d094c5c53be1794fb06193c201eb03d247ce5bd1b8350da6e37822"
    "0334b38bc7abb6eb89c763398cf36d2188a4fbdb10c2df64d8c1da2e56fafa89"
    "cc9e4facb7dfe65d6ec817c6078d6df7d40efc0c48da2a0cdcaf1dafdb7eb0cc"
    "1cf834283df27b9dac77e98d4417cfad7f3e49664699ba091be25e668e8f4aac"
    "3708cf1396067b468e2f1e92955592e5e543a313495ff6d09d499010d5f89136"
    "defb1442cfc3a0fdeaff54ec958ca626096320291fa5f5c6a937d20752908cab",
    16,
)
D = int(
    "08a044bc0852023455ed4c96aed5a79f2a12c1e1fc8108d423a4638dcbb994cf"
    "71d5d3115863aa7b74890e296d816cf6bf00a56e66bc9a22b1b9f2c3cd9b6467"
    "2342ff913d8d81330c75339a46065336e238d6ae91f37983bcef9bc1ec43f609"
    "981eb03557f6018d511af4dced5f397af3f5c62dbcc56a4838f829e639767193"
    "416e24b160183966ff89a71c3cabbd99d477b383878eb6aa97f72869c575f71a"
    "46771daff07f4b66e403b6e4bc8aa445e679799225bb7e7b63c1a29eb837c05a"
    "16fbcfda2f841b1887b591977c0159e780c7aa7569fbdc0aa92496beeb3aac71"
    "84a636fba0ae0ae61c03c4c0b573273bec6311fbf5b52f83039113fb00b16221",
    16,
)


def b64url(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def sign_id_token(nonce: str) -> str:
    now = int(time.time())
    header = {"alg": "RS256", "kid": "test-key", "typ": "JWT"}
    claims = {
        "iss": ISSUER,
        "sub": "alice-subject",
        "aud": "client-id",
        "exp": now + 3600,
        "iat": now,
        "auth_time": now,
        "nonce": nonce,
        "email": "alice@example.test",
        "email_verified": True,
    }
    signing_input = (
        b64url(json.dumps(header, separators=(",", ":")).encode())
        + "."
        + b64url(json.dumps(claims, separators=(",", ":")).encode())
    )
    digest = hashlib.sha256(signing_input.encode()).digest()
    prefix = bytes.fromhex("3031300d060960864801650304020105000420")
    t = prefix + digest
    em = b"\x00\x01" + b"\xff" * (256 - 3 - len(t)) + b"\x00" + t
    sig = pow(int.from_bytes(em, "big"), D, N).to_bytes(256, "big")
    return signing_input + "." + b64url(sig)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def send_json(self, status: int, body: dict):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        path = urllib.parse.urlparse(self.path).path
        if path == "/.well-known/openid-configuration":
            self.send_json(200, {
                "issuer": ISSUER,
                "authorization_endpoint": f"{ISSUER}/authorize",
                "token_endpoint": f"{ISSUER}/token",
                "jwks_uri": f"{ISSUER}/jwks",
                "userinfo_endpoint": f"{ISSUER}/userinfo",
                "revocation_endpoint": f"{ISSUER}/revoke",
            })
        elif path == "/jwks":
            n = N.to_bytes((N.bit_length() + 7) // 8, "big")
            self.send_json(200, {"keys": [{
                "kty": "RSA", "kid": "test-key", "use": "sig", "alg": "RS256",
                "n": b64url(n), "e": "AQAB",
            }]})
        elif path == "/userinfo":
            self.send_json(200, {
                "sub": "alice-subject",
                "email": "alice@example.test",
                "email_verified": True,
            })
        elif path == "/health":
            self.send_json(200, {"ok": True})
        else:
            self.send_json(404, {"error": "not_found"})

    def do_POST(self):
        path = urllib.parse.urlparse(self.path).path
        length = int(self.headers.get("Content-Length", "0"))
        form = urllib.parse.parse_qs(self.rfile.read(length).decode())
        if path == "/token":
            grant = form.get("grant_type", [""])[0]
            if grant == "refresh_token":
                self.send_json(200, {
                    "access_token": "refreshed-access-token",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": "refresh-2",
                })
            else:
                code = form.get("code", [""])[0]
                self.send_json(200, {
                    "access_token": "access-token",
                    "id_token": sign_id_token(code),
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "refresh_token": "refresh-1",
                })
        elif path == "/revoke":
            self.send_json(200, {})
        else:
            self.send_json(404, {"error": "not_found"})


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 8080), Handler).serve_forever()
