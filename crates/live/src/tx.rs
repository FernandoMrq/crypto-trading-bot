//! EIP-155 legacy transactions: RLP encoding, signing digest, signature and transaction hash.
//! BSC accepts legacy transactions with chain id 56, which keeps the encoding small and checkable
//! against the EIP's own published vector.

use sha3::{Digest, Keccak256};

use crate::keystore::{Address, Wallet, WalletError, recover};

pub fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

fn rlp_bytes(out: &mut Vec<u8>, b: &[u8]) {
    if b.len() == 1 && b[0] < 0x80 {
        out.push(b[0]);
    } else {
        rlp_header(out, 0x80, b.len());
        out.extend_from_slice(b);
    }
}

fn rlp_header(out: &mut Vec<u8>, base: u8, len: usize) {
    if len < 56 {
        out.push(base + len as u8);
    } else {
        let be = (len as u64).to_be_bytes();
        let skip = be.iter().take_while(|b| **b == 0).count();
        out.push(base + 55 + (8 - skip) as u8);
        out.extend_from_slice(&be[skip..]);
    }
}

/// Integers are big-endian without leading zeros; zero is the empty string.
fn rlp_uint(out: &mut Vec<u8>, v: u128) {
    let be = v.to_be_bytes();
    let skip = be.iter().take_while(|b| **b == 0).count();
    rlp_bytes(out, &be[skip..]);
}

fn rlp_list(items: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.len() + 9);
    rlp_header(&mut out, 0xc0, items.len());
    out.extend_from_slice(&items);
    out
}

/// A legacy transaction to a fixed recipient (this bot never deploys contracts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTx {
    pub nonce: u64,
    pub gas_price: u128,
    pub gas_limit: u64,
    pub to: Address,
    pub value: u128,
    pub data: Vec<u8>,
    pub chain_id: u64,
}

/// A signed transaction: the bytes `eth_sendRawTransaction` takes, their keccak hash, and the
/// address the signature recovers to (which the executor compares with the wallet before use).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedTx {
    pub raw: Vec<u8>,
    pub hash: [u8; 32],
    pub signer: Option<Address>,
}

impl LegacyTx {
    fn fields(&self, out: &mut Vec<u8>) {
        rlp_uint(out, u128::from(self.nonce));
        rlp_uint(out, self.gas_price);
        rlp_uint(out, u128::from(self.gas_limit));
        rlp_bytes(out, self.to.as_bytes());
        rlp_uint(out, self.value);
        rlp_bytes(out, &self.data);
    }

    /// EIP-155 signing digest: `keccak(rlp([nonce, gasPrice, gas, to, value, data, chainId, 0, 0]))`.
    pub fn signing_digest(&self) -> [u8; 32] {
        let mut items = Vec::new();
        self.fields(&mut items);
        rlp_uint(&mut items, u128::from(self.chain_id));
        rlp_uint(&mut items, 0);
        rlp_uint(&mut items, 0);
        keccak(&rlp_list(items))
    }

    pub(crate) fn sign(&self, wallet: &Wallet) -> Result<SignedTx, WalletError> {
        let digest = self.signing_digest();
        let (rs, odd) = wallet.sign_digest(&digest)?;
        let v = u128::from(self.chain_id) * 2 + 35 + u128::from(odd);
        let mut items = Vec::new();
        self.fields(&mut items);
        rlp_uint(&mut items, v);
        for half in rs.chunks(32) {
            let skip = half.iter().take_while(|b| **b == 0).count();
            rlp_bytes(&mut items, &half[skip..]);
        }
        let raw = rlp_list(items);
        Ok(SignedTx {
            hash: keccak(&raw),
            raw,
            signer: recover(&digest, &rs, odd),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rlp(f: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut out = Vec::new();
        f(&mut out);
        hex::encode(out)
    }

    #[test]
    fn rlp_matches_the_yellow_paper_examples() {
        assert_eq!(rlp(|o| rlp_bytes(o, b"dog")), "83646f67");
        assert_eq!(rlp(|o| rlp_bytes(o, b"")), "80");
        assert_eq!(rlp(|o| rlp_uint(o, 0)), "80");
        assert_eq!(rlp(|o| rlp_uint(o, 15)), "0f");
        assert_eq!(rlp(|o| rlp_uint(o, 1024)), "820400");
        let mut items = Vec::new();
        rlp_bytes(&mut items, b"cat");
        rlp_bytes(&mut items, b"dog");
        assert_eq!(hex::encode(rlp_list(items)), "c88363617483646f67");
        assert_eq!(hex::encode(rlp_list(Vec::new())), "c0");
        let long = [b'a'; 56];
        assert_eq!(rlp(|o| rlp_bytes(o, &long)).get(..4), Some("b838"));
    }

    /// The worked example of EIP-155 (nonce 9, 20 gwei, 21000 gas, 1 ether, chain id 1).
    #[test]
    fn eip155_vector_signs_to_the_published_transaction() {
        let tx = LegacyTx {
            nonce: 9,
            gas_price: 20_000_000_000,
            gas_limit: 21_000,
            to: Address::from_bytes([0x35; 20]),
            value: 1_000_000_000_000_000_000,
            data: Vec::new(),
            chain_id: 1,
        };
        assert_eq!(
            hex::encode(tx.signing_digest()),
            "daf5a779ae972f972197303d7b574746c7ef83eadac0f2791ad23db92e4c8e53"
        );
        let wallet = Wallet::from_test_key([0x46; 32]);
        let signed = tx.sign(&wallet).unwrap();
        assert_eq!(
            hex::encode(&signed.raw),
            "f86c098504a817c800825208943535353535353535353535353535353535353535880de0b6b3a76400008025a028ef61340bd939bc2195fe537567866003e1a15d3c71ff63e1590620aa636276a067cbe9d8997f761aecb703304b3800ccf555c9f3dc64214b297fb1966a3b6d83"
        );
        assert_eq!(keccak(&signed.raw), signed.hash);
        assert_eq!(signed.signer, Some(wallet.address()));
    }

    #[test]
    fn recovery_names_the_signer_and_nobody_else() {
        let wallet = Wallet::from_test_key([0x46; 32]);
        let digest = keccak(b"anything");
        let (mut rs, odd) = wallet.sign_digest(&digest).unwrap();
        assert_eq!(recover(&digest, &rs, odd), Some(wallet.address()));
        assert_ne!(recover(&digest, &rs, !odd), Some(wallet.address()));
        rs[5] ^= 1;
        assert_ne!(recover(&digest, &rs, odd), Some(wallet.address()));
    }

    #[test]
    fn chain_56_uses_v_of_147_or_148() {
        let tx = LegacyTx {
            nonce: 0,
            gas_price: 1_000_000_000,
            gas_limit: 21_000,
            to: Address::from_bytes([1; 20]),
            value: 0,
            data: Vec::new(),
            chain_id: 56,
        };
        let raw = tx.sign(&Wallet::from_test_key([7; 32])).unwrap().raw;
        // v = 56 * 2 + 35 + parity, one byte (0x93 or 0x94) just before the two 32-byte scalars.
        let v_pos = raw.len() - 2 * 33 - 1;
        assert!(matches!(raw[v_pos], 0x93 | 0x94), "{raw:02x?}");
    }
}
