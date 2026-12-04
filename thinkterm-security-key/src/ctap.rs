//! CTAP2, the commands a FIDO2 security key answers, in their CBOR form
//! (Client to Authenticator Protocol 2.1, §6). Requests are built in the
//! canonical key order the specification asks for: integer keys ascending,
//! the positive ones first, and text keys shorter first.

use ciborium::Value;

pub const MAKE_CREDENTIAL: u8 = 0x01;
pub const GET_ASSERTION: u8 = 0x02;
pub const GET_INFO: u8 = 0x04;
pub const CLIENT_PIN: u8 = 0x06;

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
        ciborium::into_writer(&params, &mut bytes).expect("a Value always encodes");
    }
    bytes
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
        }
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

/// authenticatorMakeCredential, for a new SSH key.
pub fn make_credential(
    rp_id: &str,
    client_data_hash: &[u8; 32],
    user_id: &[u8],
    user_name: &str,
    algorithm: i64,
    resident: bool,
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
    if resident {
        params.push((int(7), Value::Map(vec![(text("rk"), Value::Bool(true))])));
    }
    if let Some(pin) = pin {
        params.push((int(8), Value::Bytes(pin.param.clone())));
        params.push((int(9), int(pin.protocol.into())));
    }
    Value::Map(params)
}

/// A new credential, as authenticatorMakeCredential answers.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCredential {
    pub credential_id: Vec<u8>,
    /// Its public key, as COSE gives it.
    pub public_key: Value,
    pub flags: u8,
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
        Ok(Self {
            credential_id,
            public_key,
            flags,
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
}

pub fn client_pin(
    protocol: u8,
    subcommand: u8,
    key_agreement: Option<Value>,
    pin_hash_enc: Option<Vec<u8>>,
    permissions: Option<(u8, &str)>,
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
        params.push((int(10), text(rp_id)));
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
        assert_eq!(
            cose_p256_coordinates(&credential.public_key),
            Some((vec![1; 32], vec![2; 32]))
        );
    }
}
