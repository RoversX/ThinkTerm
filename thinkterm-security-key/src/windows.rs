//! Security keys on Windows, through its WebAuthn API (webauthn.dll).
//! Since Windows 10 1903 only an administrator may talk to a FIDO key
//! directly; everyone else goes through this API, which shows Windows'
//! own dialog for the touch and the PIN. It asks no domain of the caller:
//! the credential's application, `ssh:`, is its relying party.
//!
//! The SSH data to sign is given as the "client data": Windows hashes it
//! with SHA-256 without reading it, which makes the key sign exactly what
//! an SSH server checks -- as OpenSSH for Windows does.

use crate::ctap::{Assertion, NewCredential};
use crate::keyfile::{self, SkKey};
use crate::{EnrollRequest, KeyError, Platform, Prompt};
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Networking::WindowsWebServices::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// How long Windows' dialog waits for the key.
const TIMEOUT_MS: u32 = 60_000;

/// `text` as Windows takes it: UTF-16, ending in a zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn error(hr: HRESULT) -> KeyError {
    // SAFETY: returns a static string for any HRESULT.
    let name = unsafe { WebAuthNGetErrorName(hr) };
    // SAFETY: the name is a static, zero-terminated wide string.
    let name = unsafe { name.to_string() }.unwrap_or_default();
    match name.as_str() {
        // The person cancelled, or let the dialog time out: Windows does
        // not tell the two apart.
        "NotAllowedError" => KeyError::Cancelled,
        "InvalidStateError" | "NotFoundError" => KeyError::WrongKey,
        "NotSupportedError" => KeyError::UnsupportedAlgorithm,
        _ => KeyError::Device(format!("{name} ({:#010x})", hr.0)),
    }
}

/// Security keys through Windows' dialog.
pub struct WebAuthnPlatform;

impl Platform for WebAuthnPlatform {
    fn sign(
        &self,
        key: &SkKey,
        message: &[u8],
        prompt: &mut dyn Prompt,
    ) -> Result<Vec<u8>, KeyError> {
        // Windows' dialog, one at a time.
        let _keys = crate::take_keys(prompt)?;
        let rp_id = wide(&key.application);
        let mut data = message.to_vec();
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: data.len() as u32,
            pbClientDataJSON: data.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut handle = key.key_handle.clone();
        let mut credential = WEBAUTHN_CREDENTIAL {
            dwVersion: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
            cbId: handle.len() as u32,
            pbId: handle.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        };
        // SAFETY: an all-zero options struct is its documented empty value;
        // version 1 makes Windows read only the fields set below.
        let mut options: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS =
            unsafe { std::mem::zeroed() };
        options.dwVersion = 1;
        options.dwTimeoutMilliseconds = TIMEOUT_MS;
        options.CredentialList = WEBAUTHN_CREDENTIALS {
            cCredentials: 1,
            pCredentials: &mut credential,
        };
        options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM;
        options.dwUserVerificationRequirement = if key.needs_verification() {
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
        } else {
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED
        };
        // SAFETY: every pointer handed over points at data alive until the
        // call returns: the strings, the message and the key handle above.
        // The assertion returned is Windows' own, read below and then freed
        // once with WebAuthNFreeAssertion.
        let assertion = unsafe {
            let hwnd = GetForegroundWindow();
            let raw = WebAuthNAuthenticatorGetAssertion(
                hwnd,
                PCWSTR(rp_id.as_ptr()),
                &client_data,
                Some(&options),
            )
            .map_err(|err| error(err.code()))?;
            let read = |ptr: *const u8, len: u32| {
                if ptr.is_null() {
                    vec![]
                } else {
                    std::slice::from_raw_parts(ptr, len as usize).to_vec()
                }
            };
            let assertion = Assertion {
                auth_data: read((*raw).pbAuthenticatorData, (*raw).cbAuthenticatorData),
                signature: read((*raw).pbSignature, (*raw).cbSignature),
            };
            WebAuthNFreeAssertion(raw);
            assertion
        };
        crate::signature::ssh_signature(key, &assertion).map_err(KeyError::Other)
    }

    /// Windows lets only an administrator talk to a security key itself,
    /// and its WebAuthn API lists no key a security key keeps.
    fn kept_keys(&self, _prompt: &mut dyn Prompt) -> Result<Vec<SkKey>, KeyError> {
        Err(KeyError::ListNeedsAdministrator)
    }

    fn enroll(&self, request: &EnrollRequest, prompt: &mut dyn Prompt) -> Result<SkKey, KeyError> {
        let _keys = crate::take_keys(prompt)?;
        let rp_id = wide(&request.application);
        let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: PCWSTR(rp_id.as_ptr()),
            pwszName: PCWSTR(rp_id.as_ptr()),
            pwszIcon: PCWSTR::null(),
        };
        let user_name = wide("openssh");
        let mut user_id = if request.resident {
            keyfile::random_bytes::<32>().to_vec()
        } else {
            vec![0u8; 32]
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: user_id.len() as u32,
            pbId: user_id.as_mut_ptr(),
            pwszName: PCWSTR(user_name.as_ptr()),
            pwszIcon: PCWSTR::null(),
            pwszDisplayName: PCWSTR(user_name.as_ptr()),
        };
        let mut parameter = WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
            dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
            lAlg: request.algorithm.cose() as i32,
        };
        let parameters = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: 1,
            pCredentialParameters: &mut parameter,
        };
        let mut challenge = keyfile::random_bytes::<32>().to_vec();
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: challenge.len() as u32,
            pbClientDataJSON: challenge.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        // SAFETY: as for the assertion options: zero is empty, version 1
        // limits what Windows reads to the fields set here.
        let mut options: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS =
            unsafe { std::mem::zeroed() };
        options.dwVersion = 1;
        options.dwTimeoutMilliseconds = TIMEOUT_MS;
        options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM;
        options.bRequireResidentKey = BOOL::from(request.resident);
        options.dwUserVerificationRequirement = if request.verify_required {
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
        } else {
            WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED
        };
        options.dwAttestationConveyancePreference = WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_NONE;
        // As OpenSSH does, and as `CtapPlatform::enroll`: a key kept on
        // the security key is listed only for a request that names it or
        // brings the PIN, one that needs the PIN is used only with it, and
        // a security key that cannot hold to that makes neither.
        let level = if request.verify_required {
            Some(WEBAUTHN_USER_VERIFICATION_REQUIRED)
        } else if request.resident {
            Some(WEBAUTHN_USER_VERIFICATION_OPTIONAL_WITH_CREDENTIAL_ID_LIST)
        } else {
            None
        };
        let mut protect = WEBAUTHN_CRED_PROTECT_EXTENSION_IN {
            dwCredProtect: level.unwrap_or_default(),
            bRequireCredProtect: BOOL::from(true),
        };
        let mut extension = WEBAUTHN_EXTENSION {
            pwszExtensionIdentifier: WEBAUTHN_EXTENSIONS_IDENTIFIER_CRED_PROTECT,
            cbExtension: std::mem::size_of::<WEBAUTHN_CRED_PROTECT_EXTENSION_IN>() as u32,
            pvExtension: &mut protect as *mut WEBAUTHN_CRED_PROTECT_EXTENSION_IN
                as *mut core::ffi::c_void,
        };
        if level.is_some() {
            options.Extensions = WEBAUTHN_EXTENSIONS {
                cExtensions: 1,
                pExtensions: &mut extension,
            };
        }
        // SAFETY: every pointer handed over points at data alive until the
        // call returns; the attestation returned is Windows' own, read and
        // then freed once with WebAuthNFreeCredentialAttestation.
        let auth_data = unsafe {
            let hwnd = GetForegroundWindow();
            let raw = WebAuthNAuthenticatorMakeCredential(
                hwnd,
                &rp,
                &user,
                &parameters,
                &client_data,
                Some(&options),
            )
            .map_err(|err| match error(err.code()) {
                // Every FIDO2 key makes ECDSA keys: what it could not do,
                // asked to keep or need the PIN for one, is protect it.
                KeyError::UnsupportedAlgorithm
                    if level.is_some() && request.algorithm == crate::SkAlgorithm::EcdsaP256 =>
                {
                    KeyError::CannotProtect
                }
                other => other,
            })?;
            let data = if (*raw).pbAuthenticatorData.is_null() {
                vec![]
            } else {
                std::slice::from_raw_parts(
                    (*raw).pbAuthenticatorData,
                    (*raw).cbAuthenticatorData as usize,
                )
                .to_vec()
            };
            WebAuthNFreeCredentialAttestation(Some(raw));
            data
        };
        let credential = NewCredential::from_auth_data(&auth_data)?;
        crate::new_key(request, credential)
    }
}
