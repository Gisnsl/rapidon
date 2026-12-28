#!/usr/bin/env python3
"""Virtual authenticator (WebAuthn) example.

Registers a virtual authenticator, creates a credential with
navigator.credentials.create and signs an assertion with
navigator.credentials.get — real ES256 signatures from the
driver-injected polyfill (attestation "none").

    rapidon-driver --port 4444 --allow-private-network &
    python3 tests/testserver/server.py --port 8931 &
    RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
        python3 python/examples/webauthn_example.py
"""
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import rapidon  # noqa: E402

BASE = os.environ.get("RAPIDON_TESTSERVER_URL", "http://127.0.0.1:8931")

CREATE = """
const cb = arguments[arguments.length - 1];
const challenge = new Uint8Array(32);
crypto.getRandomValues(challenge);
navigator.credentials.create({publicKey: {
  challenge,
  rp: {name: "RAPIDON Example", id: location.hostname},
  user: {id: new TextEncoder().encode("user-1"),
         name: "ahmed", displayName: "Ahmed"},
  pubKeyCredParams: [{type: "public-key", alg: -7}],
  authenticatorSelection: {residentKey: "preferred",
                           userVerification: "required"},
}}).then(c => cb(c.id)).catch(e => cb("ERR " + e.name + ": " + e.message));
"""

GET = """
const cb = arguments[arguments.length - 1];
const challenge = new Uint8Array(32);
crypto.getRandomValues(challenge);
navigator.credentials.get({publicKey: {
  challenge, rpId: location.hostname, userVerification: "required",
}}).then(c => cb(c.id)).catch(e => cb("ERR " + e.name + ": " + e.message));
"""


def main():
    with rapidon.launch(allow_private_network=True) as browser:
        page = browser.new_page()
        auth_id = page.add_virtual_authenticator(
            has_resident_key=True, has_user_verification=True,
            is_user_verified=True)
        print("authenticator:", auth_id)
        page.goto(BASE + "/")
        credential_id = page.execute_async_script(CREATE)
        print("created credential:", credential_id)
        print("stored:", page.get_credentials(auth_id))
        assertion_id = page.execute_async_script(GET)
        print("assertion credential:", assertion_id)
        print("signCount:", page.get_credentials(auth_id)[0]["signCount"])
        page.remove_virtual_authenticator(auth_id)


if __name__ == "__main__":
    main()
