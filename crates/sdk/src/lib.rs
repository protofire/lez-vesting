//! Client side of claiming to a private account.
//!
//! The private path takes the recipient's key material ([`PrivateRecipient`]: nullifier public key
//! and viewing public key), never an `AccountId`, so an arbitrary address cannot reach it. Every
//! claim pays a fresh alias (blinded address) of the private account; [`check_private_target`]
//! refuses a target before anything is signed or proven.

use lee::{AccountId, Recipient, RecipientEncryption};
use lee_core::encryption::ViewingPublicKey;
use lee_core::{EphemeralSecretKey, NullifierPublicKey, PrivateAccountKind};

/// What a private-account owner hands to a payer. Only ever goes on chain encrypted.
#[derive(Clone)]
pub struct PrivateRecipient {
    pub npk: NullifierPublicKey,
    pub vpk: ViewingPublicKey,
}

/// A fresh alias of a private account and the recovery binding that announces it to its owner.
#[derive(Clone)]
pub struct ClaimTarget {
    pub alias: AccountId,
    pub recovery: RecipientEncryption,
}

/// Why a target cannot take a private claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetError {
    /// No opening: the address is the canonical private account id, which the claim would publish.
    NotBlinded,
    /// The alias already has a recovery binding; a binding is accepted once, so the claim would be
    /// refused.
    AlreadyBound,
    /// A public account lives at the address.
    PublicAccount,
}

impl std::fmt::Display for TargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TargetError::NotBlinded => {
                "the target is not blinded: a claim would publish the private account id"
            }
            TargetError::AlreadyBound => {
                "the alias already has a recovery binding: use a fresh opening"
            }
            TargetError::PublicAccount => "a public account lives at the target address",
        })
    }
}

impl std::error::Error for TargetError {}

impl PrivateRecipient {
    /// The private account id. Never put it on chain.
    pub fn id(&self) -> AccountId {
        AccountId::for_regular_private_account(&self.npk, &self.vpk)
    }

    /// The recipient at the alias 'opening' selects.
    pub fn at(&self, opening: [u8; 32]) -> Recipient {
        Recipient {
            npk: self.npk,
            vpk: self.vpk.clone(),
            kind: PrivateAccountKind::Regular,
            opening: Some(opening),
        }
    }

    /// The alias 'opening' selects and its recovery binding encrypted under 'esk'. Both must be
    /// fresh random values per claim: an address is bound once, and the note is deterministic in
    /// 'esk'.
    pub fn alias(&self, opening: [u8; 32], esk: [u8; 32]) -> ClaimTarget {
        let recipient = self.at(opening);
        ClaimTarget {
            alias: recipient.address(),
            recovery: RecipientEncryption {
                recipient,
                esk: EphemeralSecretKey(esk),
            },
        }
    }
}

/// The check run before submitting a private claim to 'target'. 'bound' and 'public_account' are
/// what the chain (or executor state) says about 'target.address()': whether it has a recovery
/// binding, whether a public account lives there. Returns the address to pay.
pub fn check_private_target(
    target: &Recipient,
    bound: bool,
    public_account: bool,
) -> Result<AccountId, TargetError> {
    if target.opening.is_none() {
        return Err(TargetError::NotBlinded);
    }
    if bound {
        return Err(TargetError::AlreadyBound);
    }
    if public_account {
        return Err(TargetError::PublicAccount);
    }
    Ok(target.address())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lee_core::NullifierSecretKey;

    fn recipient() -> PrivateRecipient {
        let nsk = NullifierSecretKey::from(&lee_core::AuthorizationSecretKey([7; 32]));
        PrivateRecipient {
            npk: NullifierPublicKey::from(&nsk),
            vpk: ViewingPublicKey::from_seed(&[1; 32], &[2; 32]),
        }
    }

    #[test]
    fn the_check_refuses_a_raw_reused_or_public_address() {
        let r = recipient();
        let raw = Recipient {
            opening: None,
            ..r.at([0; 32])
        };
        assert_eq!(
            raw.address(),
            r.id(),
            "an unblinded recipient is the private account id"
        );
        assert_eq!(
            check_private_target(&raw, false, false),
            Err(TargetError::NotBlinded)
        );
        let t = r.alias([3; 32], [4; 32]);
        assert_eq!(
            check_private_target(&t.recovery.recipient, true, false),
            Err(TargetError::AlreadyBound)
        );
        assert_eq!(
            check_private_target(&t.recovery.recipient, false, true),
            Err(TargetError::PublicAccount)
        );
        assert_eq!(
            check_private_target(&t.recovery.recipient, false, false),
            Ok(t.alias)
        );
        assert_ne!(t.alias, r.id());
        assert_ne!(
            t.alias,
            r.alias([5; 32], [4; 32]).alias,
            "fresh opening, fresh alias"
        );
    }
}
