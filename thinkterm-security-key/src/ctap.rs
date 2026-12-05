//! CTAP2, the commands a FIDO2 security key answers, in their CBOR form
//! (Client to Authenticator Protocol 2.1, §6). Requests are built in the
//! canonical key order the specification asks for: integer keys ascending,
//! the positive ones first, and text keys shorter first.

use ciborium::Value;

pub const MAKE_CREDENTIAL: u8 = 0x01;
pub const GET_ASSERTION: u8 = 0x02;
pub const GET_INFO: u8 = 0x04;
pub const CLIENT_PIN: u8 = 0x06;
/// authenticatorCredentialManagement, CTAP 2.1.
pub const CREDENTIAL_MANAGEMENT: u8 = 0x0A;
/// The same, as keys made before CTAP 2.1 (a YubiKey 5 before firmware
/// 5.7) offer it.
pub const CREDENTIAL_MANAGEMENT_PREVIEW: u8 = 0x41;

/// What a security key said it could not do, by its CTAP status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Status {
    #[error("the security key does not hold this credential")]
    NoCredentials,
    #[error("the security key was not touched in time")]
    ActionTimeout,
    #[error("the security key refused")]
    OperationDenied,
    #[error("cancelled")]
    KeepaliveCancel,
    #[error("the security key needs its PIN")]
    PinRequired,
    #[error("wrong PIN")]
    PinInvalid,
    #[error("the PIN is blocked: too many wrong tries")]
    PinBlocked,
    #[error("too many wrong PINs: take the key out and put it back")]
    PinAuthBlocked,
    #[error("the security key has no PIN set")]
    PinNotSet,
    #[error("the security key needs a touch")]
    UserPresenceRequired,
    #[error("the security key does not support this algorithm")]
    UnsupportedAlgorithm,
    #[error("the security key reported error {0:#04x}")]
    Other(u8),
}

impl Status {
    pub fn of(code: u8) -> Self {
        match code {
            0x2E => Self::NoCredentials,
            0x2F => Self::ActionTimeout,
            0x27 => Self::OperationDenied,
            0x2D => Self::KeepaliveCancel,
            0x36 => Self::PinRequired,
            0x31 => Self::PinInvalid,
            0x32 => Self::PinBlocked,
            0x34 => Self::PinAuthBlocked,
            0x35 => Self::PinNotSet,
            0x3B => Self::UserPresenceRequired,
            0x26 => Self::UnsupportedAlgorithm,
            code => Self::Other(code),
        }
    }
}

/// A command for the key: its byte, then its parameters' CBOR map.
pub fn encode(command: u8, params: Option<Value>) -> Vec<u8> {
    let mut bytes = vec![command];
    if let Some(params) = params {
        ciborium::into_writer(&canonical(params), &mut bytes).expect("a Value always encodes");
    }
    bytes
}

/// `value` in CTAP2's canonical CBOR: every map's keys in the order their
/// encodings sort, shorter before longer, then byte by byte (RFC 7049
/// section 3.9). An authenticator may refuse any other order as invalid
/// CBOR, and a client refuses an answer in one.
pub fn canonical(value: Value) -> Value {
    match value {
        Value::Map(entries) => {
            let mut entries: Vec<(Vec<u8>, Value, Value)> = entries
                .into_iter()
                .map(|(key, value)| {
                    let key = canonical(key);
                    let mut encoded = vec![];
                    ciborium::into_writer(&key, &mut encoded).expect("a Value always encodes");
                    (encoded, key, canonical(value))
                })
                .collect();
            entries.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
            Value::Map(entries.into_iter().map(|(_, k, v)| (k, v)).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        Value::Tag(tag, inner) => Value::Tag(tag, Box::new(canonical(*inner))),
        other => other,
    }
}

/// The key's answer: a status byte, then a CBOR map unless there is none.
pub fn decode(response: &[u8]) -> Result<Option<Value>, CtapError> {
    let (&status, body) = response
        .split_first()
        .ok_or_else(|| CtapError::Malformed("an empty answer".into()))?;
    if status != 0 {
        return Err(CtapError::Status(Status::of(status)));
    }
    if body.is_empty() {
        return Ok(None);
    }
    ciborium::from_reader::<Value, _>(body)
        .map(Some)
        .map_err(|err| CtapError::Malformed(format!("{err}")))
}

#[derive(Debug, thiserror::Error)]
pub enum CtapError {
    #[error("{0}")]
    Status(Status),
    #[error("the security key answered something unreadable: {0}")]
    Malformed(String),
}

impl CtapError {
    pub fn status(&self) -> Option<Status> {
        match self {
            Self::Status(status) => Some(*status),
            Self::Malformed(_) => None,
        }
    }
}

fn int(value: i64) -> Value {
    Value::Integer(value.into())
}

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// The value at integer `key` of a CBOR map.
pub fn get(map: &Value, key: i64) -> Option<&Value> {
    let Value::Map(entries) = map else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match k {
        Value::Integer(i) if i128::from(*i) == i128::from(key) => Some(v),
        _ => None,
    })
}

/// The value at text `key` of a CBOR map.
pub fn get_text<'a>(map: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Map(entries) = map else {
        return None;
    };
    entries.iter().find_map(|(k, v)| match k {
        Value::Text(t) if t == key => Some(v),
        _ => None,
    })
}

pub fn as_bytes(value: Option<&Value>) -> Option<&[u8]> {
    match value {
        Some(Value::Bytes(bytes)) => Some(bytes),
        _ => None,
    }
}

pub fn as_int(value: Option<&Value>) -> Option<i128> {
    match value {
        Some(Value::Integer(i)) => Some(i128::from(*i)),
        _ => None,
    }
}

/// What a key says about itself (authenticatorGetInfo).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    pub versions: Vec<String>,
    /// Its options: `clientPin` (a PIN is set), `uv` (built-in
    /// verification, a fingerprint), `rk`, `makeCredUvNotRqd`.
    pub options: Vec<(String, bool)>,
    /// The PIN protocols it speaks, preferred first.
    pub pin_protocols: Vec<u8>,
    /// The COSE algorithms it signs with, where it says.
    pub algorithms: Vec<i64>,
    /// The extensions it takes: `credProtect`, `hmac-secret`...
    pub extensions: Vec<String>,
}

impl Info {
    pub fn parse(value: &Value) -> Self {
        let versions = match get(value, 1) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| match v {
                    Value::Text(t) => Some(t.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        let extensions = match get(value, 2) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| match v {
                    Value::Text(t) => Some(t.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        let options = match get(value, 4) {
            Some(Value::Map(entries)) => entries
                .iter()
                .filter_map(|(k, v)| match (k, v) {
                    (Value::Text(k), Value::Bool(v)) => Some((k.clone(), *v)),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        };
        let pin_protocols = match get(value, 6) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| as_int(Some(v)).and_then(|i| u8::try_from(i).ok()))
                .collect(),
            _ => vec![],
        };
        let algorithms = match get(value, 10) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| as_int(get_text(v, "alg")).and_then(|i| i64::try_from(i).ok()))
                .collect(),
            _ => vec![],
        };
        Self {
            versions,
            options,
            pin_protocols,
            algorithms,
            extensions,
        }
    }

    /// The command its credential management answers to: none where it
    /// has none, and the credentials kept on it cannot be read.
    pub fn credential_management(&self) -> Option<u8> {
        if self.option("credMgmt") == Some(true) {
            Some(CREDENTIAL_MANAGEMENT)
        } else if self.option("credentialMgmtPreview") == Some(true) {
            Some(CREDENTIAL_MANAGEMENT_PREVIEW)
        } else {
            None
        }
    }

    /// Whether it can protect a credential it keeps (`credProtect`).
    pub fn protects_credentials(&self) -> bool {
        self.extensions.iter().any(|e| e == "credProtect")
    }

    pub fn option(&self, name: &str) -> Option<bool> {
        self.options
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| *v)
    }

    /// Whether the key has a PIN set.
    pub fn has_pin(&self) -> bool {
        self.option("clientPin") == Some(true)
    }

    /// The PIN protocol to use: 2 where offered (CTAP 2.1), else 1.
    pub fn pin_protocol(&self) -> u8 {
        if self.pin_protocols.contains(&2) {
            2
        } else {
            1
        }
    }
}

/// Proof of the PIN for one request: `pinUvAuthParam` and its protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinAuth {
    pub param: Vec<u8>,
    pub protocol: u8,
}

/// authenticatorGetAssertion for one credential.
pub fn get_assertion(
    rp_id: &str,
    client_data_hash: &[u8; 32],
    credential_id: &[u8],
    user_presence: bool,
    pin: Option<&PinAuth>,
) -> Value {
    let mut params = vec![
        (int(1), text(rp_id)),
        (int(2), Value::Bytes(client_data_hash.to_vec())),
        (
            int(3),
            Value::Array(vec![Value::Map(vec![
                (text("id"), Value::Bytes(credential_id.to_vec())),
                (text("type"), text("public-key")),
            ])]),
        ),
    ];
    // "up" is on unless turned off; saying so is only needed to turn it off,
    // which also makes the request silent: a probe for the credential.
    if !user_presence {
        params.push((int(5), Value::Map(vec![(text("up"), Value::Bool(false))])));
    }
    if let Some(pin) = pin {
        params.push((int(6), Value::Bytes(pin.param.clone())));
        params.push((int(7), int(pin.protocol.into())));
    }
    Value::Map(params)
}

/// A key's signature for a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assertion {
    /// rpIdHash (32) | flags (1) | signCount (4) | extensions.
    pub auth_data: Vec<u8>,
    /// DER for ECDSA, 64 bytes for Ed25519.
    pub signature: Vec<u8>,
}

impl Assertion {
    pub fn parse(value: &Value) -> Result<Self, CtapError> {
        let auth_data = as_bytes(get(value, 2))
            .ok_or_else(|| CtapError::Malformed("no authenticator data".into()))?
            .to_vec();
        let signature = as_bytes(get(value, 3))
            .ok_or_else(|| CtapError::Malformed("no signature".into()))?
            .to_vec();
        Ok(Self {
            auth_data,
            signature,
        })
    }
}

/// credProtect's levels: what a credential the key keeps needs before the
/// key will use it, or even say it has it.
pub mod cred_protect {
    /// Only a request that names it by its id, or one with the PIN.
    pub const WITH_ID: u8 = 2;
    /// Only a request with the PIN, whatever else.
    pub const UV_REQUIRED: u8 = 3;
}

/// authenticatorMakeCredential, for a new SSH key.
#[allow(clippy::too_many_arguments)]
pub fn make_credential(
    rp_id: &str,
    client_data_hash: &[u8; 32],
    user_id: &[u8],
    user_name: &str,
    algorithm: i64,
    resident: bool,
    cred_protect: Option<u8>,
    pin: Option<&PinAuth>,
) -> Value {
    let mut params = vec![
        (int(1), Value::Bytes(client_data_hash.to_vec())),
        (int(2), Value::Map(vec![(text("id"), text(rp_id))])),
        (
            int(3),
            Value::Map(vec![
                (text("id"), Value::Bytes(user_id.to_vec())),
                (text("name"), text(user_name)),
            ]),
        ),
        (
            int(4),
            Value::Array(vec![Value::Map(vec![
                (text("alg"), int(algorithm)),
                (text("type"), text("public-key")),
            ])]),
        ),
    ];
    if let Some(level) = cred_protect {
        params.push((
            int(6),
            Value::Map(vec![(text("credProtect"), int(level.into()))]),
        ));
    }
    if resident {
        params.push((int(7), Value::Map(vec![(text("rk"), Value::Bool(true))])));
    }
    if let Some(pin) = pin {
        params.push((int(8), Value::Bytes(pin.param.clone())));
        params.push((int(9), int(pin.protocol.into())));
    }
    Value::Map(params)
}

/// authenticatorCredentialManagement's subcommands.
pub mod cred_mgmt {
    pub const ENUMERATE_RPS_BEGIN: u8 = 0x02;
    pub const ENUMERATE_RPS_NEXT: u8 = 0x03;
    pub const ENUMERATE_CREDENTIALS_BEGIN: u8 = 0x04;
    pub const ENUMERATE_CREDENTIALS_NEXT: u8 = 0x05;
}

/// What a credential management request's PIN proof is made over: the
/// subcommand, then its parameters as CBOR.
pub fn credential_management_message(subcommand: u8, params: Option<&Value>) -> Vec<u8> {
    let mut message = vec![subcommand];
    if let Some(params) = params {
        ciborium::into_writer(params, &mut message).expect("a Value always encodes");
    }
    message
}

/// authenticatorCredentialManagement: `subcommand` with its `params`; the
/// PIN's proof for those that need one (the "next" ones do not).
pub fn credential_management(
    subcommand: u8,
    params: Option<Value>,
    pin: Option<&PinAuth>,
) -> Value {
    let mut map = vec![(int(1), int(subcommand.into()))];
    if let Some(params) = params {
        map.push((int(2), params));
    }
    if let Some(pin) = pin {
        map.push((int(3), int(pin.protocol.into())));
        map.push((int(4), Value::Bytes(pin.param.clone())));
    }
    Value::Map(map)
}

/// The parameters naming one relying party, by its id's hash.
pub fn rp_id_hash_params(rp_id_hash: &[u8]) -> Value {
    Value::Map(vec![(int(1), Value::Bytes(rp_id_hash.to_vec()))])
}

/// A credential a key keeps, as credential management lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct KeptCredential {
    pub credential_id: Vec<u8>,
    /// Its public key, as COSE gives it.
    pub public_key: Value,
    pub user_id: Vec<u8>,
    pub user_name: String,
    /// Its credProtect level; 1, none, where the key does not say.
    pub cred_protect: u8,
}

impl KeptCredential {
    pub fn parse(value: &Value) -> Result<Self, CtapError> {
        let malformed = |what: &str| CtapError::Malformed(what.into());
        let user = get(value, 6).ok_or_else(|| malformed("no user"))?;
        let credential_id = as_bytes(get(value, 7).and_then(|d| get_text(d, "id")))
            .ok_or_else(|| malformed("no credential id"))?
            .to_vec();
        let public_key = get(value, 8)
            .ok_or_else(|| malformed("no public key"))?
            .clone();
        Ok(Self {
            credential_id,
            public_key,
            user_id: as_bytes(get_text(user, "id")).unwrap_or_default().to_vec(),
            user_name: match get_text(user, "name") {
                Some(Value::Text(name)) => name.clone(),
                _ => String::new(),
            },
            cred_protect: as_int(get(value, 10))
                .and_then(|n| u8::try_from(n).ok())
                .unwrap_or(1),
        })
    }
}

/// A new credential, as authenticatorMakeCredential answers.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCredential {
    pub credential_id: Vec<u8>,
    /// Its public key, as COSE gives it.
    pub public_key: Value,
    pub flags: u8,
    /// Protection reported by the authenticator in its extension output.
    pub cred_protect: Option<u8>,
}

impl NewCredential {
    pub fn parse(value: &Value) -> Result<Self, CtapError> {
        let auth_data = as_bytes(get(value, 2))
            .ok_or_else(|| CtapError::Malformed("no authenticator data".into()))?;
        Self::from_auth_data(auth_data)
    }

    /// The credential in authenticator data with attested credential data.
    pub fn from_auth_data(auth_data: &[u8]) -> Result<Self, CtapError> {
        let malformed = |what: &str| CtapError::Malformed(what.into());
        // rpIdHash (32) | flags (1) | signCount (4) | aaguid (16) |
        // credentialIdLength (2) | credentialId | credentialPublicKey...
        if auth_data.len() < 55 {
            return Err(malformed("short authenticator data"));
        }
        let flags = auth_data[32];
        if flags & 0x40 == 0 {
            return Err(malformed("no attested credential"));
        }
        let id_len = u16::from_be_bytes([auth_data[53], auth_data[54]]) as usize;
        let id_end = 55 + id_len;
        let credential_id = auth_data
            .get(55..id_end)
            .ok_or_else(|| malformed("short credential id"))?
            .to_vec();
        let mut rest = &auth_data[id_end..];
        let public_key: Value = ciborium::from_reader(&mut rest)
            .map_err(|err| CtapError::Malformed(format!("{err}")))?;
        let mut cred_protect = None;
        if flags & 0x80 != 0 {
            let extensions: Value = ciborium::from_reader(&mut rest)
                .map_err(|err| CtapError::Malformed(format!("authenticator extensions: {err}")))?;
            if !matches!(extensions, Value::Map(_)) {
                return Err(malformed("invalid authenticator extensions"));
            }
            if let Some(value) = get_text(&extensions, "credProtect") {
                match as_int(Some(value)) {
                    Some(level @ 1..=3) => cred_protect = Some(level as u8),
                    _ => return Err(malformed("invalid credProtect level")),
                }
            }
        }
        Ok(Self {
            credential_id,
            public_key,
            flags,
            cred_protect,
        })
    }
}

/// authenticatorClientPIN's subcommands.
pub mod pin_command {
    pub const GET_RETRIES: u8 = 0x01;
    pub const GET_KEY_AGREEMENT: u8 = 0x02;
    pub const GET_PIN_TOKEN: u8 = 0x05;
    pub const GET_PIN_UV_AUTH_TOKEN_USING_PIN_WITH_PERMISSIONS: u8 = 0x09;
}

/// Permissions a CTAP 2.1 PIN token is asked for.
pub mod permission {
    pub const MAKE_CREDENTIAL: u8 = 0x01;
    pub const GET_ASSERTION: u8 = 0x02;
    pub const CREDENTIAL_MANAGEMENT: u8 = 0x04;
}

/// authenticatorClientPIN. `permissions` are a CTAP 2.1 token's, with the
/// relying party they hold for, where they are for one.
pub fn client_pin(
    protocol: u8,
    subcommand: u8,
    key_agreement: Option<Value>,
    pin_hash_enc: Option<Vec<u8>>,
    permissions: Option<(u8, Option<&str>)>,
) -> Value {
    let mut params = vec![
        (int(1), int(protocol.into())),
        (int(2), int(subcommand.into())),
    ];
    if let Some(key) = key_agreement {
        params.push((int(3), key));
    }
    if let Some(hash) = pin_hash_enc {
        params.push((int(6), Value::Bytes(hash)));
    }
    if let Some((permissions, rp_id)) = permissions {
        params.push((int(9), int(permissions.into())));
        if let Some(rp_id) = rp_id {
            params.push((int(10), text(rp_id)));
        }
    }
    Value::Map(params)
}

/// A P-256 public key as COSE has it, for the PIN key agreement.
pub fn cose_p256(x: &[u8], y: &[u8], algorithm: i64) -> Value {
    Value::Map(vec![
        (int(1), int(2)),
        (int(3), int(algorithm)),
        (int(-1), int(1)),
        (int(-2), Value::Bytes(x.to_vec())),
        (int(-3), Value::Bytes(y.to_vec())),
    ])
}

/// The x and y of a COSE P-256 key.
pub fn cose_p256_coordinates(key: &Value) -> Option<(Vec<u8>, Vec<u8>)> {
    if as_int(get(key, 1)) != Some(2) || as_int(get(key, -1)) != Some(1) {
        return None;
    }
    let x = as_bytes(get(key, -2))?;
    let y = as_bytes(get(key, -3))?;
    (x.len() == 32 && y.len() == 32).then(|| (x.to_vec(), y.to_vec()))
}

/// The 32 bytes of a COSE Ed25519 key.
pub fn cose_ed25519(key: &Value) -> Option<Vec<u8>> {
    if as_int(get(key, 1)) != Some(1) || as_int(get(key, -1)) != Some(6) {
        return None;
    }
    let x = as_bytes(get(key, -2))?;
    (x.len() == 32).then(|| x.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_go_in_canonical_cbor() {
        // Keys by their encoding: shorter first, then byte by byte, at
        // every depth -- the order an authenticator may insist on.
        let value = Value::Map(vec![
            (
                int(4),
                Value::Map(vec![
                    (text("pinUvAuthToken"), Value::Bool(true)),
                    (text("up"), Value::Bool(true)),
                    (text("clientPin"), Value::Bool(true)),
                    (text("rk"), Value::Bool(true)),
                ]),
            ),
            (int(-1), int(1)),
            (int(1), int(2)),
        ]);
        let request = encode(GET_INFO, Some(value));
        let decoded: Value = ciborium::from_reader(&request[1..]).unwrap();
        let Value::Map(top) = decoded else { panic!() };
        let keys: Vec<_> = top.iter().map(|(k, _)| as_int(Some(k)).unwrap()).collect();
        assert_eq!(keys, [1, 4, -1]);
        let Value::Map(options) = &top[1].1 else {
            panic!()
        };
        let names: Vec<_> = options
            .iter()
            .map(|(k, _)| match k {
                Value::Text(t) => t.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(names, ["rk", "up", "clientPin", "pinUvAuthToken"]);
    }

    #[test]
    fn a_get_assertion_request_is_canonical_cbor() {
        let request = encode(
            GET_ASSERTION,
            Some(get_assertion("ssh:", &[0xAA; 32], &[1, 2], true, None)),
        );
        let mut expected = vec![GET_ASSERTION, 0xA3, 0x01, 0x64];
        expected.extend(b"ssh:");
        expected.extend([0x02, 0x58, 0x20]);
        expected.extend([0xAA; 32]);
        expected.extend([0x03, 0x81, 0xA2, 0x62]);
        expected.extend(b"id");
        expected.extend([0x42, 1, 2, 0x64]);
        expected.extend(b"type");
        expected.push(0x6A);
        expected.extend(b"public-key");
        assert_eq!(request, expected);
    }

    #[test]
    fn a_probe_turns_presence_off_and_a_pin_rides_along() {
        let pin = PinAuth {
            param: vec![9; 16],
            protocol: 1,
        };
        let request = get_assertion("ssh:", &[0; 32], &[1], false, Some(&pin));
        assert_eq!(
            get(&request, 5),
            Some(&Value::Map(vec![(text("up"), Value::Bool(false))]))
        );
        assert_eq!(as_bytes(get(&request, 6)), Some(&[9u8; 16][..]));
        assert_eq!(as_int(get(&request, 7)), Some(1));
    }

    #[test]
    fn answers_carry_their_status() {
        assert!(matches!(
            decode(&[0x2E]),
            Err(CtapError::Status(Status::NoCredentials))
        ));
        assert_eq!(decode(&[0]).unwrap(), None);
        let mut body = vec![0];
        ciborium::into_writer(
            &Value::Map(vec![
                (int(2), Value::Bytes(vec![1; 37])),
                (int(3), Value::Bytes(vec![2; 70])),
            ]),
            &mut body,
        )
        .unwrap();
        let answer = decode(&body).unwrap().unwrap();
        let assertion = Assertion::parse(&answer).unwrap();
        assert_eq!(assertion.auth_data, vec![1; 37]);
        assert_eq!(assertion.signature, vec![2; 70]);
    }

    #[test]
    fn info_reads_options_and_protocols() {
        let value = Value::Map(vec![
            (
                int(1),
                Value::Array(vec![text("FIDO_2_0"), text("FIDO_2_1")]),
            ),
            (
                int(4),
                Value::Map(vec![
                    (text("clientPin"), Value::Bool(true)),
                    (text("rk"), Value::Bool(true)),
                ]),
            ),
            (int(6), Value::Array(vec![int(2), int(1)])),
        ]);
        let info = Info::parse(&value);
        assert!(info.has_pin());
        assert_eq!(info.pin_protocol(), 2);
        assert_eq!(info.versions, ["FIDO_2_0", "FIDO_2_1"]);
    }

    #[test]
    fn a_new_credential_gives_its_id_and_key() {
        let key = cose_p256(&[1; 32], &[2; 32], -7);
        let mut auth_data = vec![0u8; 32];
        auth_data.push(0x41); // UP | AT
        auth_data.extend([0, 0, 0, 1]);
        auth_data.extend([0u8; 16]);
        auth_data.extend([0, 3, 7, 8, 9]);
        ciborium::into_writer(&key, &mut auth_data).unwrap();
        let answer = Value::Map(vec![
            (int(1), text("none")),
            (int(2), Value::Bytes(auth_data)),
            (int(3), Value::Map(vec![])),
        ]);
        let credential = NewCredential::parse(&answer).unwrap();
        assert_eq!(credential.credential_id, [7, 8, 9]);
        assert_eq!(credential.cred_protect, None);
        assert_eq!(
            cose_p256_coordinates(&credential.public_key),
            Some((vec![1; 32], vec![2; 32]))
        );
    }

    #[test]
    fn enrollment_uses_the_reported_protection_and_enforces_the_requested_minimum() {
        use crate::{new_key, EnrollRequest, KeyError, SkAlgorithm};
        let mut request = EnrollRequest {
            algorithm: SkAlgorithm::EcdsaP256,
            application: "ssh:".into(),
            resident: true,
            verify_required: false,
            comment: String::new(),
        };
        let mut data = vec![0; 55];
        data[32] = 0x41;
        data[54] = 1;
        data.push(42);
        ciborium::into_writer(&cose_p256(&[1; 32], &[2; 32], -7), &mut data).unwrap();
        let parse = |level| {
            let mut data = data.clone();
            if let Some(level) = level {
                data[32] |= 0x80;
                ciborium::into_writer(
                    &Value::Map(vec![(text("credProtect"), int(level))]),
                    &mut data,
                )
                .unwrap();
            }
            NewCredential::from_auth_data(&data)
        };
        for level in [None, Some(1)] {
            assert!(matches!(
                new_key(&request, parse(level).unwrap()),
                Err(KeyError::CannotProtect)
            ));
        }
        assert!(!new_key(&request, parse(Some(2)).unwrap())
            .unwrap()
            .needs_verification());
        assert!(new_key(&request, parse(Some(3)).unwrap())
            .unwrap()
            .needs_verification());
        assert!(parse(Some(4)).is_err());
        request.verify_required = true;
        assert!(matches!(
            new_key(&request, parse(Some(2)).unwrap()),
            Err(KeyError::CannotProtect)
        ));
    }
}
