//! Virtual authenticator (WebAuthn) for rapidon-driver.
//!
//! Honest architecture: the vendored engine has no WebAuthn
//! implementation (`PublicKeyCredential` is undefined; measured
//! 2026-12-26) and `crypto.subtle.generateKey` rejects ECDSA
//! (`NotSupportedError`), while SHA-256 digest and `BigInt` work.
//! So the driver owns the authenticator/credential store (the W3C
//! WebDriver virtual-authenticator endpoints below are real state,
//! not echoes) and injects a page polyfill after driver-initiated
//! navigations. The polyfill implements `navigator.credentials
//! .create/get` with real P-256 ECDSA (pure-JS BigInt curve math),
//! real `clientDataJSON`, `authenticatorData`, COSE public key and
//! CBOR `attestationObject` with `fmt: "none"`, talking to the
//! driver store over a CORS-enabled bridge endpoint. Signatures
//! verify with any standard ECDSA verifier (tested in Python).
//!
//! Limits (declared, not faked): ES256 only; attestation `none`
//! only; the polyfill exists only in documents the driver navigated
//! to (or the current document when an authenticator is added), not
//! in cross-origin child frames or documents reached purely by page
//! script before the next driver command; transports are recorded
//! but the authenticator is always the injected one.

use base64::Engine as _;
use serde_json::{json, Value};

use crate::WdError;

#[derive(Debug, Clone)]
pub struct Credential {
    pub credential_id: Vec<u8>,
    pub is_resident: bool,
    pub rp_id: Option<String>,
    pub user_handle: Option<Vec<u8>>,
    /// PKCS#8 DER private key bytes.
    pub private_key: Vec<u8>,
    /// `None` is a credential with no signature counter
    /// (W3C `signCount: null`); it round-trips as JSON null,
    /// never as 0.
    pub sign_count: Option<u64>,
    pub large_blob: Option<Vec<u8>>,
}

impl Credential {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "credentialId": b64url(&self.credential_id),
            "isResidentCredential": self.is_resident,
            "rpId": self.rp_id,
            "privateKey": b64url(&self.private_key),
            "signCount": self.sign_count,
        });
        if let Some(handle) = &self.user_handle {
            obj["userHandle"] = json!(b64url(handle));
        }
        if let Some(blob) = &self.large_blob {
            obj["largeBlob"] = json!(b64url(blob));
        }
        obj
    }
}

#[derive(Debug, Clone)]
pub struct Authenticator {
    pub id: String,
    pub protocol: String,
    pub transport: String,
    pub has_resident_key: bool,
    pub has_user_verification: bool,
    pub is_user_consenting: bool,
    pub is_user_verified: bool,
    pub credentials: Vec<Credential>,
}

impl Authenticator {
    pub fn options_json(&self) -> Value {
        json!({
            "authenticatorId": self.id,
            "protocol": self.protocol,
            "transport": self.transport,
            "hasResidentKey": self.has_resident_key,
            "hasUserVerification": self.has_user_verification,
            "isUserConsenting": self.is_user_consenting,
            "isUserVerified": self.is_user_verified,
        })
    }
}

pub fn b64url(bytes: &[u8]) -> String {
    // WebAuthn base64url is unpadded; a padded credentialId does
    // not round-trip against the value the client added.
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode base64url (padded or not) or standard base64.
pub fn b64_decode(text: &str) -> Result<Vec<u8>, WdError> {
    let trimmed = text.trim();
    for engine in [
        &base64::engine::general_purpose::URL_SAFE,
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        &base64::engine::general_purpose::STANDARD,
    ] {
        if let Ok(bytes) = engine.decode(trimmed) {
            return Ok(bytes);
        }
    }
    Err(WdError::invalid_argument(format!(
        "value is not valid base64url: {text:?}"
    )))
}

/// Parse + validate an Add Virtual Authenticator body. W3C:
/// `protocol` and `transport` are required enum strings; the
/// four flags are optional booleans. Anything else (missing,
/// null, wrong type, unknown enum value) is invalid argument,
/// never silently defaulted.
pub fn parse_authenticator(id: String, body: &Value) -> Result<Authenticator, WdError> {
    if !body.is_object() {
        return Err(WdError::invalid_argument(
            "virtual authenticator parameters must be an object",
        ));
    }
    let protocol = match body.get("protocol").and_then(|v| v.as_str()) {
        Some(p @ ("ctap1/u2f" | "ctap2" | "ctap2_1")) => p.to_string(),
        _ => {
            return Err(WdError::invalid_argument(
                "virtual authenticator protocol must be \"ctap1/u2f\", \
                 \"ctap2\" or \"ctap2_1\"",
            ))
        }
    };
    let transport = match body.get("transport").and_then(|v| v.as_str()) {
        Some(t @ ("usb" | "ble" | "nfc" | "internal" | "hybrid" | "smart-card")) => {
            t.to_string()
        }
        _ => {
            return Err(WdError::invalid_argument(
                "virtual authenticator transport must be \"usb\", \"ble\", \
                 \"nfc\", \"internal\", \"hybrid\" or \"smart-card\"",
            ))
        }
    };
    let flag = |key: &str, default: bool| -> Result<bool, WdError> {
        match body.get(key) {
            None => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(WdError::invalid_argument(format!(
                "virtual authenticator {key} must be a boolean"
            ))),
        }
    };
    Ok(Authenticator {
        id,
        protocol,
        transport,
        has_resident_key: flag("hasResidentKey", false)?,
        has_user_verification: flag("hasUserVerification", false)?,
        is_user_consenting: flag("isUserConsenting", true)?,
        is_user_verified: flag("isUserVerified", false)?,
        credentials: Vec::new(),
    })
}

/// Parse + validate an Add Credential body. The private key must be
/// PKCS#8 DER for an EC key (checked structurally here; the curve
/// math happens in the injected polyfill when signing).
pub fn parse_credential(body: &Value) -> Result<Credential, WdError> {
    let credential_id = body
        .get("credentialId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            WdError::invalid_argument("credential requires \"credentialId\" (base64url)")
        })?;
    let private_key = body
        .get("privateKey")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            WdError::invalid_argument(
                "credential requires \"privateKey\" (base64url PKCS#8)",
            )
        })?;
    let private_key = b64_decode(private_key)?;
    validate_pkcs8_ec(&private_key)?;
    Ok(Credential {
        credential_id: b64_decode(credential_id)?,
        is_resident: body
            .get("isResidentCredential")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        rp_id: body
            .get("rpId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        user_handle: match body.get("userHandle").and_then(|v| v.as_str()) {
            Some(text) => Some(b64_decode(text)?),
            None => None,
        },
        private_key,
        // Explicit null = no signature counter (preserved);
        // absent defaults to 0 for the polyfill bridge, whose
        // own storeCredential payload always carries a number.
        sign_count: match body.get("signCount") {
            Some(Value::Null) => None,
            other => Some(other.and_then(|v| v.as_u64()).unwrap_or(0)),
        },
        large_blob: match body.get("largeBlob").and_then(|v| v.as_str()) {
            Some(text) => Some(b64_decode(text)?),
            None => None,
        },
    })
}

/// Minimal DER walk: SEQUENCE { INTEGER, SEQUENCE { OID ecPublicKey,
/// OID prime256v1 }, OCTET STRING { SEQUENCE { INTEGER 1,
/// OCTET STRING 32-byte scalar, ... } } }. Rejects anything else so
/// a stored credential can actually sign later.
pub fn validate_pkcs8_ec(der: &[u8]) -> Result<(), WdError> {
    fn read_tlv<'a>(data: &'a [u8], pos: &mut usize) -> Result<(u8, &'a [u8]), WdError> {
        let invalid = || {
            WdError::invalid_argument(
                "privateKey is not a PKCS#8 EC (prime256v1) private key",
            )
        };
        if *pos + 2 > data.len() {
            return Err(invalid());
        }
        let tag = data[*pos];
        *pos += 1;
        let first_len = data[*pos];
        *pos += 1;
        let len = if first_len & 0x80 == 0 {
            first_len as usize
        } else {
            let n = (first_len & 0x7f) as usize;
            if n == 0 || n > 2 || *pos + n > data.len() {
                return Err(invalid());
            }
            let mut value = 0usize;
            for _ in 0..n {
                value = (value << 8) | data[*pos] as usize;
                *pos += 1;
            }
            value
        };
        if *pos + len > data.len() {
            return Err(invalid());
        }
        let content = &data[*pos..*pos + len];
        *pos += len;
        Ok((tag, content))
    }
    let invalid = || {
        WdError::invalid_argument(
            "privateKey is not a PKCS#8 EC (prime256v1) private key",
        )
    };
    let mut pos = 0;
    let (tag, outer) = read_tlv(der, &mut pos)?;
    if tag != 0x30 {
        return Err(invalid());
    }
    let mut p = 0;
    let (tag, _version) = read_tlv(outer, &mut p)?;
    if tag != 0x02 {
        return Err(invalid());
    }
    let (tag, alg) = read_tlv(outer, &mut p)?;
    if tag != 0x30 {
        return Err(invalid());
    }
    // OID 1.2.840.10045.2.1 (ecPublicKey) and 1.2.840.10045.3.1.7
    // (prime256v1), DER content bytes.
    const EC_PUBLIC_KEY_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const PRIME256V1_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    let mut ap = 0;
    let (tag, oid) = read_tlv(alg, &mut ap)?;
    if tag != 0x06 || oid != EC_PUBLIC_KEY_OID {
        return Err(invalid());
    }
    let (tag, curve) = read_tlv(alg, &mut ap)?;
    if tag != 0x06 || curve != PRIME256V1_OID {
        return Err(invalid());
    }
    let (tag, octet) = read_tlv(outer, &mut p)?;
    if tag != 0x04 {
        return Err(invalid());
    }
    let mut ep = 0;
    let (tag, ec_private) = read_tlv(octet, &mut ep)?;
    if tag != 0x30 {
        return Err(invalid());
    }
    let mut kp = 0;
    let (tag, _v) = read_tlv(ec_private, &mut kp)?;
    if tag != 0x02 {
        return Err(invalid());
    }
    let (tag, scalar) = read_tlv(ec_private, &mut kp)?;
    if tag != 0x04 || scalar.len() != 32 {
        return Err(invalid());
    }
    Ok(())
}

/// The injected page polyfill. `driver_base` is e.g.
/// `http://127.0.0.1:4444`; the bridge endpoint is CORS-enabled.
pub fn polyfill_script(driver_base: &str, session_id: &str) -> String {
    POLYFILL
        .replace("__RAPIDON_DRIVER_BASE__", driver_base)
        .replace("__RAPIDON_SESSION_ID__", session_id)
}

const POLYFILL: &str = r#"
(function () {
  if (window.__rapidonWebAuthn) return;
  window.__rapidonWebAuthn = true;
  var BASE = "__RAPIDON_DRIVER_BASE__";
  var SID = "__RAPIDON_SESSION_ID__";

  // ---- byte helpers ----
  function toBytes(buf) {
    if (buf == null) return new Uint8Array(0);
    if (buf instanceof ArrayBuffer) return new Uint8Array(buf);
    if (ArrayBuffer.isView(buf)) return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    if (Array.isArray(buf)) return new Uint8Array(buf);
    throw new TypeError("expected BufferSource");
  }
  function b64url(bytes) {
    var bin = "";
    for (var i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }
  function unb64url(text) {
    var s = String(text).replace(/-/g, "+").replace(/_/g, "/");
    while (s.length % 4) s += "=";
    var bin = atob(s);
    var out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }
  function concat() {
    var total = 0, i;
    for (i = 0; i < arguments.length; i++) total += arguments[i].length;
    var out = new Uint8Array(total), off = 0;
    for (i = 0; i < arguments.length; i++) { out.set(arguments[i], off); off += arguments[i].length; }
    return out;
  }
  function utf8(text) { return new TextEncoder().encode(text); }
  function sha256(bytes) {
    return crypto.subtle.digest("SHA-256", bytes).then(function (h) { return new Uint8Array(h); });
  }
  function randomBytes(n) {
    var out = new Uint8Array(n);
    crypto.getRandomValues(out);
    return out;
  }

  // ---- P-256 (BigInt) ----
  var P = BigInt("0xffffffff00000001000000000000000000000000ffffffffffffffffffffffff");
  var A = P - 3n;
  var B = BigInt("0x5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b");
  var GX = BigInt("0x6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296");
  var GY = BigInt("0x4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5");
  var N = BigInt("0xffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551");
  function mod(x, m) { var r = x % m; return r < 0n ? r + m : r; }
  function inv(x, m) {
    var a = mod(x, m), b = m, u = 1n, v = 0n;
    while (a !== 0n) {
      var q = b / a, t = a; a = b - q * a; b = t;
      t = u; u = v - q * u; v = t;
    }
    return mod(v, m);
  }
  function pointAdd(p1, p2) {
    if (!p1) return p2;
    if (!p2) return p1;
    var lam;
    if (p1.x === p2.x) {
      if (mod(p1.y + p2.y, P) === 0n) return null;
      lam = mod((3n * p1.x * p1.x + A) * inv(2n * p1.y, P), P);
    } else {
      lam = mod((p2.y - p1.y) * inv(p2.x - p1.x, P), P);
    }
    var x = mod(lam * lam - p1.x - p2.x, P);
    var y = mod(lam * (p1.x - x) - p1.y, P);
    return { x: x, y: y };
  }
  function pointMul(k, point) {
    var result = null, addend = point || { x: GX, y: GY };
    var scalar = mod(k, N);
    while (scalar > 0n) {
      if (scalar & 1n) result = pointAdd(result, addend);
      addend = pointAdd(addend, addend);
      scalar >>= 1n;
    }
    return result;
  }
  function bytesToBig(bytes) {
    var v = 0n;
    for (var i = 0; i < bytes.length; i++) v = (v << 8n) | BigInt(bytes[i]);
    return v;
  }
  function bigToBytes(v, len) {
    var out = new Uint8Array(len);
    for (var i = len - 1; i >= 0; i--) { out[i] = Number(v & 255n); v >>= 8n; }
    return out;
  }
  function randomScalar() {
    for (;;) {
      var d = bytesToBig(randomBytes(32));
      if (d >= 1n && d < N) return d;
    }
  }
  function ecdsaSign(d, hashBytes) {
    var z = bytesToBig(hashBytes);
    for (;;) {
      var k = randomScalar();
      var point = pointMul(k);
      var r = mod(point.x, N);
      if (r === 0n) continue;
      var s = mod(inv(k, N) * (z + r * d), N);
      if (s === 0n) continue;
      if (s > N / 2n) s = N - s;
      return derSig(r, s);
    }
  }
  function derInt(v) {
    var bytes = bigToBytes(v, 32);
    var i = 0;
    while (i < bytes.length - 1 && bytes[i] === 0 && !(bytes[i + 1] & 0x80)) i++;
    var body = bytes.slice(i);
    if (body[0] & 0x80) body = concat(new Uint8Array([0]), body);
    return concat(new Uint8Array([0x02, body.length]), body);
  }
  function derSig(r, s) {
    var body = concat(derInt(r), derInt(s));
    return concat(new Uint8Array([0x30, body.length]), body);
  }
  // PKCS#8 DER for a P-256 scalar (+ public point), and the inverse.
  function pkcs8Encode(d, q) {
    var ecPrivate = concat(
      new Uint8Array([0x30, 0x77, 0x02, 0x01, 0x01, 0x04, 0x20]),
      bigToBytes(d, 32),
      new Uint8Array([0xa0, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
                      0xa1, 0x44, 0x03, 0x42, 0x00, 0x04]),
      bigToBytes(q.x, 32), bigToBytes(q.y, 32));
    var alg = new Uint8Array([0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
                              0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]);
    var body = concat(new Uint8Array([0x02, 0x01, 0x00]), alg,
                      new Uint8Array([0x04, ecPrivate.length]), ecPrivate);
    // body is 147 bytes: DER long-form length.
    return concat(new Uint8Array([0x30, 0x81, body.length]), body);
  }
  function readTlv(data, pos) {
    var tag = data[pos++];
    var first = data[pos++];
    var len;
    if (first & 0x80) {
      var n = first & 0x7f;
      len = 0;
      for (var i = 0; i < n; i++) len = (len << 8) | data[pos++];
    } else len = first;
    return { tag: tag, content: data.slice(pos, pos + len), next: pos + len };
  }
  function pkcs8Scalar(der) {
    var outer = readTlv(der, 0).content;
    var p = 0, t;
    t = readTlv(outer, p); p = t.next;            // version
    t = readTlv(outer, p); p = t.next;            // algorithm
    t = readTlv(outer, p);                        // octet string
    var ec = readTlv(t.content, 0).content;
    var q = 0;
    t = readTlv(ec, q); q = t.next;               // version
    t = readTlv(ec, q);                           // scalar octet string
    return bytesToBig(t.content);
  }

  // ---- CBOR (the subset attestation needs) ----
  function cborHead(major, value) {
    var mt = major << 5;
    if (value < 24) return new Uint8Array([mt | value]);
    if (value < 256) return new Uint8Array([mt | 24, value]);
    if (value < 65536) return new Uint8Array([mt | 25, value >> 8, value & 255]);
    return new Uint8Array([mt | 26, (value >>> 24) & 255, (value >>> 16) & 255,
                           (value >>> 8) & 255, value & 255]);
  }
  function cborInt(v) { return v >= 0 ? cborHead(0, v) : cborHead(1, -1 - v); }
  function cborBytes(b) { return concat(cborHead(2, b.length), b); }
  function cborText(s) { var b = utf8(s); return concat(cborHead(3, b.length), b); }
  function coseKey(q) {
    return concat(
      cborHead(5, 5),
      cborInt(1), cborInt(2),
      cborInt(3), cborInt(-7),
      cborInt(-1), cborInt(1),
      cborInt(-2), cborBytes(bigToBytes(q.x, 32)),
      cborInt(-3), cborBytes(bigToBytes(q.y, 32)));
  }

  // ---- driver bridge ----
  function bridge(action, payload) {
    var body = payload || {};
    body.action = action;
    return fetch(BASE + "/session/" + SID + "/rapidon/webauthn/bridge", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    }).then(function (resp) {
      return resp.json().then(function (data) {
        if (!resp.ok || (data.value && data.value.error)) {
          throw new Error("rapidon webauthn bridge: " +
            ((data.value && data.value.message) || resp.status));
        }
        return data.value;
      });
    });
  }

  function domError(name, message) {
    var err = new Error(message);
    err.name = name;
    return err;
  }
  function checkRpId(rpId) {
    var host = location.hostname;
    if (rpId !== host && !host.endsWith("." + rpId)) {
      throw domError("SecurityError",
        "rpId " + rpId + " is not a registrable domain suffix of " + host);
    }
  }
  function clientData(type, challenge) {
    return utf8(JSON.stringify({
      type: type,
      challenge: b64url(challenge),
      origin: location.origin,
      crossOrigin: false
    }));
  }
  function flags(auth, attested) {
    var f = 0x01; // user present
    if (auth.hasUserVerification && auth.isUserVerified) f |= 0x04;
    if (attested) f |= 0x40;
    return f;
  }
  function checkUserVerification(auth, required) {
    if (required === "required" &&
        !(auth.hasUserVerification && auth.isUserVerified)) {
      throw domError("NotAllowedError",
        "user verification required but the virtual authenticator " +
        "has not verified the user");
    }
  }

  function AuthenticatorResponse() {}
  function AuthenticatorAttestationResponse() {}
  AuthenticatorAttestationResponse.prototype = Object.create(AuthenticatorResponse.prototype);
  function AuthenticatorAssertionResponse() {}
  AuthenticatorAssertionResponse.prototype = Object.create(AuthenticatorResponse.prototype);

  function PublicKeyCredential(init) {
    this.id = init.id;
    this.rawId = init.rawId;
    this.response = init.response;
    this.type = "public-key";
    this.authenticatorAttachment = init.authenticatorAttachment || "platform";
  }
  PublicKeyCredential.prototype.getClientExtensionResults = function () { return {}; };
  PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable =
    function () { return Promise.resolve(true); };
  PublicKeyCredential.isConditionalMediationAvailable =
    function () { return Promise.resolve(false); };
  window.PublicKeyCredential = PublicKeyCredential;
  window.AuthenticatorResponse = AuthenticatorResponse;
  window.AuthenticatorAttestationResponse = AuthenticatorAttestationResponse;
  window.AuthenticatorAssertionResponse = AuthenticatorAssertionResponse;

  async function createCredential(options) {
    var pk = options && options.publicKey;
    if (!pk) throw new TypeError("navigator.credentials.create requires publicKey");
    var rpId = (pk.rp && pk.rp.id) || location.hostname;
    checkRpId(rpId);
    var params = pk.pubKeyCredParams || [];
    var supportsEs256 = params.some(function (p) { return p.alg === -7; });
    if (params.length && !supportsEs256) {
      throw domError("NotSupportedError",
        "rapidon virtual authenticator supports ES256 (-7) only");
    }
    var state = await bridge("state");
    var auth = state.authenticators[0];
    if (!auth) {
      throw domError("NotAllowedError",
        "no virtual authenticator registered for this session");
    }
    if (!auth.isUserConsenting) {
      throw domError("NotAllowedError", "user did not consent");
    }
    var selection = pk.authenticatorSelection || {};
    var resident = selection.residentKey === "required" ||
                   selection.requireResidentKey === true;
    if (resident && !auth.hasResidentKey) {
      throw domError("NotSupportedError",
        "resident key required but authenticator hasResidentKey=false");
    }
    checkUserVerification(auth, selection.userVerification);
    var excluded = pk.excludeCredentials || [];
    for (var i = 0; i < excluded.length; i++) {
      var excludedId = b64url(toBytes(excluded[i].id));
      var exists = auth.credentials.some(function (c) {
        return c.rpId === rpId &&
               b64url(unb64url(c.credentialId)) === excludedId;
      });
      if (exists) {
        throw domError("InvalidStateError",
          "excluded credential already exists for this rpId");
      }
    }
    var d = randomScalar();
    var q = pointMul(d);
    var credentialId = randomBytes(32);
    var challenge = toBytes(pk.challenge);
    var cdj = clientData("webauthn.create", challenge);
    var rpHash = await sha256(utf8(rpId));
    var authData = concat(
      rpHash,
      new Uint8Array([flags(auth, true), 0, 0, 0, 0]),
      new Uint8Array(16),
      new Uint8Array([credentialId.length >> 8, credentialId.length & 255]),
      credentialId,
      coseKey(q));
    var attestationObject = concat(
      cborHead(5, 3),
      cborText("fmt"), cborText("none"),
      cborText("attStmt"), cborHead(5, 0),
      cborText("authData"), cborBytes(authData));
    var userHandle = pk.user && pk.user.id ? toBytes(pk.user.id) : null;
    await bridge("storeCredential", {
      authenticatorId: auth.authenticatorId,
      credentialId: b64url(credentialId),
      isResidentCredential: resident ||
        selection.residentKey === "preferred",
      rpId: rpId,
      userHandle: userHandle ? b64url(userHandle) : null,
      privateKey: b64url(pkcs8Encode(d, q)),
      signCount: 0
    });
    var response = new AuthenticatorAttestationResponse();
    response.clientDataJSON = cdj.buffer;
    response.attestationObject = attestationObject.buffer;
    response.getAuthenticatorData = function () { return authData.buffer; };
    response.getPublicKeyAlgorithm = function () { return -7; };
    response.getTransports = function () { return [auth.transport]; };
    response.getPublicKey = function () {
      // SubjectPublicKeyInfo for P-256.
      var spki = concat(new Uint8Array([
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
        0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
        0x03, 0x42, 0x00, 0x04]), bigToBytes(q.x, 32), bigToBytes(q.y, 32));
      return spki.buffer;
    };
    return new PublicKeyCredential({
      id: b64url(credentialId),
      rawId: credentialId.buffer,
      response: response,
      authenticatorAttachment: auth.transport === "internal" ? "platform" : "cross-platform"
    });
  }

  async function getCredential(options) {
    var pk = options && options.publicKey;
    if (!pk) throw new TypeError("navigator.credentials.get requires publicKey");
    var rpId = pk.rpId || location.hostname;
    checkRpId(rpId);
    var state = await bridge("state");
    var allow = pk.allowCredentials || [];
    var allowIds = allow.map(function (c) { return b64url(toBytes(c.id)); });
    var found = null;
    for (var i = 0; i < state.authenticators.length && !found; i++) {
      var auth = state.authenticators[i];
      for (var j = 0; j < auth.credentials.length; j++) {
        var cred = auth.credentials[j];
        if (cred.rpId !== rpId) continue;
        if (allowIds.length &&
            allowIds.indexOf(b64url(unb64url(cred.credentialId))) < 0) continue;
        found = { auth: auth, cred: cred };
        break;
      }
    }
    if (!found) {
      throw domError("NotAllowedError",
        "no credential for rpId " + rpId + " in the virtual authenticator");
    }
    if (!found.auth.isUserConsenting) {
      throw domError("NotAllowedError", "user did not consent");
    }
    checkUserVerification(found.auth, pk.userVerification);
    var signCount = (found.cred.signCount || 0) + 1;
    var challenge = toBytes(pk.challenge);
    var cdj = clientData("webauthn.get", challenge);
    var rpHash = await sha256(utf8(rpId));
    var authData = concat(rpHash, new Uint8Array([
      flags(found.auth, false),
      (signCount >>> 24) & 255, (signCount >>> 16) & 255,
      (signCount >>> 8) & 255, signCount & 255]));
    var cdHash = await sha256(cdj);
    var signedHash = await sha256(concat(authData, cdHash));
    var d = pkcs8Scalar(unb64url(found.cred.privateKey));
    var signature = ecdsaSign(d, signedHash);
    await bridge("updateSignCount", {
      authenticatorId: found.auth.authenticatorId,
      credentialId: found.cred.credentialId,
      signCount: signCount
    });
    var credentialId = unb64url(found.cred.credentialId);
    var response = new AuthenticatorAssertionResponse();
    response.clientDataJSON = cdj.buffer;
    response.authenticatorData = authData.buffer;
    response.signature = signature.buffer;
    response.userHandle = found.cred.userHandle
      ? unb64url(found.cred.userHandle).buffer : null;
    return new PublicKeyCredential({
      id: b64url(credentialId),
      rawId: credentialId.buffer,
      response: response,
      authenticatorAttachment: found.auth.transport === "internal" ? "platform" : "cross-platform"
    });
  }

  if (!navigator.credentials) {
    Object.defineProperty(navigator, "credentials", { value: {} });
  }
  navigator.credentials.create = function (options) {
    return createCredential(options);
  };
  navigator.credentials.get = function (options) {
    return getCredential(options);
  };
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64url_roundtrip_and_variants() {
        let bytes = [0xfb, 0xff, 0x00, 0x01];
        assert_eq!(b64_decode(&b64url(&bytes)).unwrap(), bytes);
        assert_eq!(b64_decode("-_8AAQ").unwrap(), bytes);
        assert_eq!(b64_decode("-_8AAQ==").unwrap(), bytes);
        assert!(b64_decode("!!!not base64!!!").is_err());
    }

    #[test]
    fn pkcs8_validation() {
        // Minimal structurally-valid PKCS#8 P-256 key (scalar 1..32).
        let mut der = vec![
            0x30, 0x41, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86,
            0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
            0x3d, 0x03, 0x01, 0x07, 0x04, 0x27, 0x30, 0x25, 0x02, 0x01, 0x01,
            0x04, 0x20,
        ];
        der.extend(1u8..=32);
        assert!(validate_pkcs8_ec(&der).is_ok());
        assert!(validate_pkcs8_ec(&[0x30, 0x00]).is_err());
        assert!(validate_pkcs8_ec(b"not der").is_err());
    }

    #[test]
    fn authenticator_parsing() {
        let auth = parse_authenticator(
            "auth-1".into(),
            &json!({"protocol": "ctap2", "transport": "internal",
                    "hasResidentKey": true, "isUserVerified": true}),
        )
        .unwrap();
        assert!(auth.has_resident_key);
        assert!(auth.is_user_consenting);
        assert!(parse_authenticator(
            "a".into(),
            &json!({"protocol": "fido3"})
        )
        .is_err());
        assert!(parse_authenticator(
            "a".into(),
            &json!({"transport": "carrier-pigeon"})
        )
        .is_err());
    }
}

/// Bridge used by the injected polyfill, served directly by the
/// HTTP layer against the shared store (never through the session
/// thread: the page is blocked in execute_async waiting for
/// navigator.credentials.create/get, so queueing behind it would
/// deadlock). The session id in the URL is the capability; CORS is
/// enabled on this route only.
pub fn bridge(
    store: &std::sync::Mutex<Vec<Authenticator>>,
    body: &Value,
) -> Result<Value, WdError> {
    let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let mut store = store.lock().unwrap();
    fn find<'a>(
        store: &'a mut [Authenticator],
        id: &str,
    ) -> Result<&'a mut Authenticator, WdError> {
        store.iter_mut().find(|auth| auth.id == id).ok_or_else(|| {
            WdError::invalid_argument(format!(
                "no virtual authenticator with id {id:?}"
            ))
        })
    }
    match action {
        "state" => Ok(json!({
            "authenticators": store.iter().map(|auth| {
                let mut value = auth.options_json();
                value["credentials"] = Value::Array(
                    auth.credentials.iter().map(|c| c.to_json()).collect(),
                );
                value
            }).collect::<Vec<_>>(),
        })),
        "storeCredential" => {
            let authenticator_id = body
                .get("authenticatorId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let credential = parse_credential(body)?;
            let authenticator = find(&mut store, &authenticator_id)?;
            authenticator
                .credentials
                .retain(|c| c.credential_id != credential.credential_id);
            authenticator.credentials.push(credential);
            Ok(json!({"stored": true}))
        }
        "updateSignCount" => {
            let authenticator_id = body
                .get("authenticatorId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let credential_id = b64_decode(
                body.get("credentialId")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default(),
            )?;
            let sign_count =
                body.get("signCount").and_then(|v| v.as_u64()).unwrap_or(0);
            let authenticator = find(&mut store, &authenticator_id)?;
            for credential in &mut authenticator.credentials {
                if credential.credential_id == credential_id {
                    credential.sign_count = Some(sign_count);
                }
            }
            Ok(json!({"updated": true}))
        }
        other => Err(WdError::invalid_argument(format!(
            "unknown webauthn bridge action {other:?}"
        ))),
    }
}
