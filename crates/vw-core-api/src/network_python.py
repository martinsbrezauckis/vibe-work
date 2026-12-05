"""Make a key-free Settings HTTPS request with the guarded model adapter's trust policy.

network_python.rs supplies the guard and stdin. The reply contains no address,
response body or exception text.
"""
import asyncio
import json
import os
import ssl
import sys

from vibe.utils.http import VibeAsyncHTTPClient


async def main():
    request = json.load(sys.stdin)
    for key, value in request["settings"].items():
        os.environ[key] = value
    install_system_trust_guard()  # noqa: F821 - the Rust caller prepends the launcher guard
    from mistralai_vibe_local_harness.vibe._ssl import build_ssl_context

    try:
        async with VibeAsyncHTTPClient(
            verify=build_ssl_context(
                use_system_trust_store=bool(request.get("systemTrustStore"))
            ),
            timeout=15,
            follow_redirects=False,
        ) as client:
            async with client.stream("GET", request["url"]) as response:
                return {"kind": "reached", "status": response.status_code}
    except Exception as error:
        seen = set()
        while error is not None and id(error) not in seen:
            seen.add(id(error))
            if isinstance(error, ssl.SSLCertVerificationError):
                # A bounded vocabulary, never a peer-controlled subject or address.
                reason = error.verify_message.lower()
                reasons = {
                    "missing authority key identifier": "it lacks an authority key identifier",
                    "missing subject key identifier": "it lacks a subject key identifier",
                    "ca cert does not include key usage extension": "its authority lacks a key usage extension",
                    "basic constraints of ca cert not marked critical": "its authority's basic constraints are not marked critical",
                }
                return {"kind": "certificate", "reason": reasons.get(reason)}
            error = error.__cause__ or error.__context__
        return {"kind": "failed"}


print(json.dumps(asyncio.run(main())))
