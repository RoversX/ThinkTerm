"""Yubico's python-fido2, as the client, against ThinkTerm's software key:
whether the two agree on CTAP 2.1 -- PIN protocols 1 and 2, credProtect,
credential management, and the signatures.

The software key is the one ThinkTerm's own client is tested against, and
shares its PIN code: an independent client agreeing with it is what says
both read the specification as Yubico does.

    cargo build -p thinkterm-security-key --features soft --example soft_bridge
    python3 -m venv /tmp/fido2-venv && /tmp/fido2-venv/bin/pip install fido2
    SK_BRIDGE=<target>/debug/examples/soft_bridge \
        /tmp/fido2-venv/bin/python -I thinkterm-security-key/tools/check_with_python_fido2.py
"""
import hashlib, os, struct, subprocess, sys
from fido2.ctap import CtapDevice, CtapError
from fido2.hid import CAPABILITY, CTAPHID
from fido2.ctap2 import Ctap2, ClientPin, CredentialManagement
from fido2.ctap2.pin import PinProtocolV1, PinProtocolV2
from fido2.cose import CoseKey

BRIDGE = os.environ.get("SK_BRIDGE") or sys.exit("SK_BRIDGE: the soft_bridge example's path")
PIN = "246810"
results = []

def check(name, ok, detail=""):
    results.append((name, ok))
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail else ""))

class Bridge(CtapDevice):
    def __init__(self, *args):
        self.p = subprocess.Popen([BRIDGE, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    @property
    def capabilities(self):
        return CAPABILITY.CBOR
    def call(self, cmd, data=b"", event=None, on_keepalive=None):
        assert cmd == CTAPHID.CBOR, cmd
        self.p.stdin.write(struct.pack(">I", len(data)) + data)
        self.p.stdin.flush()
        n = struct.unpack(">I", self.p.stdout.read(4))[0]
        return self.p.stdout.read(n)
    def close(self):
        self.p.stdin.close(); self.p.wait()
    @classmethod
    def list_devices(cls):
        return iter(())

def run(protocol_cls):
    v = protocol_cls.VERSION
    dev = Bridge(PIN)
    ctap = Ctap2(dev)
    info = ctap.info
    check(f"v{v} info: credMgmt + credProtect + PIN protocols",
          info.options.get("credMgmt") and "credProtect" in info.extensions and v in info.pin_uv_protocols,
          f"protocols={info.pin_uv_protocols} ext={info.extensions}")
    protocol = protocol_cls()
    client_pin = ClientPin(ctap, protocol)
    retries = client_pin.get_pin_retries()[0]
    try:
        client_pin.get_pin_token("000000", ClientPin.PERMISSION.MAKE_CREDENTIAL, "ssh:")
        check(f"v{v} wrong PIN refused", False)
    except CtapError as e:
        check(f"v{v} wrong PIN refused", e.code == CtapError.ERR.PIN_INVALID, str(e.code))
    check(f"v{v} a wrong PIN costs a try", client_pin.get_pin_retries()[0] == retries - 1)
    token = client_pin.get_pin_token(PIN, ClientPin.PERMISSION.MAKE_CREDENTIAL | ClientPin.PERMISSION.GET_ASSERTION, "ssh:")
    check(f"v{v} PIN token", len(token) == 32, f"{len(token)} bytes")
    check(f"v{v} the right PIN resets the tries", client_pin.get_pin_retries()[0] == 8)

    made = {}
    for alg, name, resident, protect in [(-7, "ecdsa kept, credProtect 2", True, 2),
                                         (-8, "ed25519 kept, credProtect 3", True, 3),
                                         (-7, "ecdsa needs PIN, credProtect 3", False, 3),
                                         (-7, "ecdsa plain", False, None)]:
        cdh = hashlib.sha256(os.urandom(16)).digest()
        ext = {"credProtect": protect} if protect else None
        opts = {"rk": True} if resident else None
        att = ctap.make_credential(cdh, {"id": "ssh:"}, {"id": os.urandom(32), "name": "openssh"},
                                   [{"type": "public-key", "alg": alg}], extensions=ext, options=opts,
                                   pin_uv_param=protocol.authenticate(token, cdh), pin_uv_protocol=v)
        cred = att.auth_data.credential_data
        made[name] = (cred.credential_id, cred.public_key, protect, resident)
        check(f"v{v} make {name}", cred.public_key[3] == alg,
              f"ext out={att.auth_data.extensions}")
        if protect:
            check(f"v{v} {name}: credProtect said back in its authenticator data",
                  (att.auth_data.extensions or {}).get("credProtect") == protect,
                  f"{att.auth_data.extensions}")

    for name, (cid, pub, protect, resident) in made.items():
        cdh = hashlib.sha256(b"sign " + name.encode()).digest()
        allow = [{"type": "public-key", "id": cid}]
        if protect == 3:
            try:
                ctap.get_assertion("ssh:", cdh, allow)
                check(f"v{v} {name}: no use without the PIN", False)
            except CtapError as e:
                check(f"v{v} {name}: no use without the PIN", e.code == CtapError.ERR.NO_CREDENTIALS, str(e.code))
            tok = client_pin.get_pin_token(PIN, ClientPin.PERMISSION.GET_ASSERTION, "ssh:")
            a = ctap.get_assertion("ssh:", cdh, allow, pin_uv_param=protocol.authenticate(tok, cdh), pin_uv_protocol=v)
        else:
            a = ctap.get_assertion("ssh:", cdh, allow)
        try:
            a.verify(cdh, pub)
            check(f"v{v} {name}: its signature verifies", True)
        except Exception as e:
            check(f"v{v} {name}: its signature verifies", False, repr(e))

    cm_token = client_pin.get_pin_token(PIN, ClientPin.PERMISSION.CREDENTIAL_MGMT)
    cm = CredentialManagement(ctap, protocol, cm_token)
    rps = cm.enumerate_rps()
    ids = [rp[CredentialManagement.RESULT.RP]["id"] for rp in rps]
    check(f"v{v} credential management lists the party", "ssh:" in ids, f"{ids}")
    rp_hash = hashlib.sha256(b"ssh:").digest()
    creds = cm.enumerate_creds(rp_hash)
    listed = {c[CredentialManagement.RESULT.CREDENTIAL_ID]["id"]: c for c in creds}
    kept = [n for n, m in made.items() if m[3]]
    check(f"v{v} credential management lists the kept keys, and only those",
          sorted(listed) == sorted(made[n][0] for n in kept), f"{len(listed)} listed")
    for n in kept:
        c = listed.get(made[n][0])
        if c is None:
            continue
        check(f"v{v} {n}: listed with its credProtect", c.get(CredentialManagement.RESULT.CRED_PROTECT) == made[n][2],
              f"{c.get(CredentialManagement.RESULT.CRED_PROTECT)}")
        check(f"v{v} {n}: listed with its public key", c[CredentialManagement.RESULT.PUBLIC_KEY] == made[n][1])
    try:
        CredentialManagement(ctap, protocol, os.urandom(32)).enumerate_rps()
        check(f"v{v} credential management refuses a wrong token", False)
    except CtapError as e:
        check(f"v{v} credential management refuses a wrong token", e.code == CtapError.ERR.PIN_AUTH_INVALID, str(e.code))
    dev.close()

for p in (PinProtocolV1, PinProtocolV2):
    try:
        run(p)
    except Exception as e:
        import traceback; traceback.print_exc()
        check(f"v{p.VERSION} ran through", False, repr(e))
failed = [n for n, ok in results if not ok]
print(f"\n{len(results) - len(failed)}/{len(results)} passed")
sys.exit(1 if failed else 0)
