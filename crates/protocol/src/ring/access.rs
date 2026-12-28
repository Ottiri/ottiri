//! What a Desktop sends to Ottiri's access server (`POST /v2/access`): a request signed with
//! its own member key, and the Ring's Roster chain, so that the server can check by itself
//! that the Desktop belongs to the Ring. `services/push/ACCESS.md` describes both sides.

use super::{b64, Role, RosterChain, SignError, Signer};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Domain separation of the signature: the signed bytes are this, then the request string.
pub const ACCESS_CONTEXT: &str = "ottiri-access-v1\n";

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PREFIX: &str = "OTT";
const LETTERS: usize = 16;

/// An access code: 80 random bits, as 16 characters that cannot be mistaken for each other.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessCode(String);

impl fmt::Debug for AccessCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessCode(…)")
    }
}

impl AccessCode {
    pub fn random() -> Result<Self, getrandom::Error> {
        let mut bytes = [0; LETTERS];
        getrandom::getrandom(&mut bytes)?;
        // 256 is a multiple of 32, so every character is equally likely.
        let letters = bytes.map(|byte| char::from(ALPHABET[usize::from(byte % 32)]));
        Ok(Self(letters.iter().collect()))
    }

    /// A code as somebody typed or pasted it.
    pub fn parse(text: &str) -> Option<Self> {
        let text: String = text
            .chars()
            .filter(|c| !c.is_ascii_whitespace() && *c != '-')
            .map(|c| match c.to_ascii_uppercase() {
                'I' | 'L' => '1',
                'O' => '0',
                other => other,
            })
            .collect();
        let letters = text.strip_prefix(&PREFIX.replace('O', "0"))?;
        let known = |c: char| c.is_ascii() && ALPHABET.contains(&(c as u8));
        (letters.len() == LETTERS && letters.chars().all(known)).then(|| Self(letters.into()))
    }

    /// What is sent and hashed.
    pub fn canonical(&self) -> String {
        format!("{PREFIX}{}", self.0)
    }

    /// What people see.
    pub fn shown(&self) -> String {
        let part = |at: usize| &self.0[at * 4..at * 4 + 4];
        format!("{PREFIX}-{}-{}-{}-{}", part(0), part(1), part(2), part(3))
    }
}

/// One operation. Times are Unix seconds, lengths seconds; no end is for life.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AccessOp {
    Pass,
    Redeem {
        code: String,
    },
    List,
    Create {
        id: String,
        label: String,
        length: Option<u64>,
        code: String,
    },
    /// Changes when the access of a used grant ends.
    Set {
        id: String,
        #[serde(rename = "endsAt")]
        ends_at: Option<u64>,
    },
    Revoke {
        id: String,
    },
    Delete {
        id: String,
    },
}

/// The body of `POST /v2/access`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedAccess {
    /// b64u of the request JSON; the signature covers this string as it is.
    pub request: String,
    pub sign_key: String,
    pub sig: String,
    /// The whole chain, from version 1.
    pub rosters: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    pub owner: bool,
    pub ends_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pass {
    pub token: String,
    pub expires_at: u64,
}

/// The answer to `pass` and `redeem`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Granted {
    pub access: Access,
    pub pass: Pass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrantState {
    Unused,
    Active,
    Ended,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    pub label: String,
    pub state: GrantState,
    pub length: Option<u64>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub ends_at: Option<u64>,
}

/// The answer to every owner operation.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Grants {
    pub grants: Vec<Grant>,
}

#[derive(Debug)]
pub enum AccessError {
    /// The signer is not a Desktop of the chain's newest Roster.
    NotADesktop,
    Sign(SignError),
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccessError::NotADesktop => write!(f, "the signer is not a Desktop of this Ring"),
            AccessError::Sign(e) => write!(f, "signing failed: {e}"),
        }
    }
}

impl std::error::Error for AccessError {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Wire<'a> {
    v: u8,
    ring_id: String,
    at: u64,
    op: &'a AccessOp,
}

/// The bytes a Desktop signs: the context, then the request string exactly as sent.
pub fn access_message(request: &str) -> Vec<u8> {
    format!("{ACCESS_CONTEXT}{request}").into_bytes()
}

/// Builds and signs a request for the chain's Ring at `at` (Unix seconds).
pub fn sign_access(
    chain: &RosterChain,
    signer: &dyn Signer,
    at: u64,
    op: &AccessOp,
) -> Result<SignedAccess, AccessError> {
    let key = signer.sign_key();
    match chain.member(&key) {
        Some(m) if m.role == Role::Desktop => {}
        _ => return Err(AccessError::NotADesktop),
    }
    let wire = Wire {
        v: 1,
        ring_id: chain.ring_id().to_string(),
        at,
        op,
    };
    let json = serde_json::to_string(&wire).expect("plain strings and numbers always serialize");
    let request = b64::encode(json.as_bytes());
    let sig = signer
        .sign(&access_message(&request))
        .map_err(AccessError::Sign)?;
    Ok(SignedAccess {
        request,
        sign_key: key.to_string(),
        sig: b64::encode(&sig),
        rosters: chain
            .versions()
            .iter()
            .map(|r| r.token().to_string())
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_survives_how_people_type_it() {
        let code = AccessCode::random().unwrap();
        assert_ne!(code, AccessCode::random().unwrap());
        assert_eq!(code.shown().len(), 23);
        for typed in [
            code.shown(),
            code.canonical(),
            format!("  {} \n", code.shown().to_lowercase().replace('-', " ")),
        ] {
            assert_eq!(AccessCode::parse(&typed).as_ref(), Some(&code), "{typed}");
        }
        let read = AccessCode::parse("ott-oOiI-lL00-1111-ABCD").unwrap();
        assert_eq!(read.canonical(), "OTT001111001111ABCD");
        for wrong in [
            "",
            "OTT",
            "OTT-1234",
            "OTT-UUUU-0000-0000-0000",
            "0000000000000000",
        ] {
            assert!(AccessCode::parse(wrong).is_none(), "{wrong}");
        }
        assert!(!format!("{code:?}").contains(&code.canonical()[3..]));
    }

    #[test]
    fn operations_have_the_agreed_form() {
        let json = |op: &AccessOp| serde_json::to_string(op).unwrap();
        assert_eq!(json(&AccessOp::Pass), r#"{"type":"pass"}"#);
        let set = AccessOp::Set {
            id: "a".into(),
            ends_at: None,
        };
        assert_eq!(json(&set), r#"{"type":"set","id":"a","endsAt":null}"#);
        let create = AccessOp::Create {
            id: "a".into(),
            label: "b".into(),
            length: None,
            code: "c".into(),
        };
        assert_eq!(
            json(&create),
            r#"{"type":"create","id":"a","label":"b","length":null,"code":"c"}"#
        );
    }
}

#[cfg(test)]
#[path = "access_properties.rs"]
mod properties;
