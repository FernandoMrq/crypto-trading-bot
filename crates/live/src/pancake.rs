//! PancakeSwap V2 transaction construction and the allowlist every transaction must pass before it
//! is signed.
//!
//! Only four shapes exist: buy with BNB (fee-on-transfer-safe swap), sell for BNB
//! (fee-on-transfer-safe swap), an ERC-20 `approve` of the router for exactly the amount sold, and
//! a zero-value self-transfer that cancels a stuck nonce. Calldata is hand-encoded; the checker
//! decodes it again and trusts nothing the builder said, so a bug in one cannot hide in the other.

use bot_core::{Amount, after_tax, amount_out};

use crate::keystore::Address;

pub const BSC_CHAIN_ID: u64 = 56;

pub const ROUTER_HEX: &str = "0x10ED43C718714eb63d5aA57B78B54704E256024E";
pub const FACTORY_HEX: &str = "0xcA143Ce32Fe78f1f7019d7d551a6402fC5350c73";
pub const WBNB_HEX: &str = "0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c";
/// keccak256 of the deployed bytecode, read from BSC mainnet on 2026-11-29. `Router.WETH()` and
/// `Router.factory()` returned the WBNB and factory addresses above at that time.
pub const ROUTER_CODE_HASH: &str =
    "69aef35de7236f9ae83edadff736f01ea40edd8919b2e73d87dea5d3255b8c3e";
pub const FACTORY_CODE_HASH: &str =
    "9e8d17faaee69b053be6ac65b2b2c317741d770cb5fbdd9512536d17e9e076ca";

pub const SEL_BUY: [u8; 4] = [0xb6, 0xf9, 0xde, 0x95];
pub const SEL_SELL: [u8; 4] = [0x79, 0x1a, 0xc9, 0x47];
pub const SEL_APPROVE: [u8; 4] = [0x09, 0x5e, 0xa7, 0xb3];
pub const SEL_GET_RESERVES: [u8; 4] = [0x09, 0x02, 0xf1, 0xac];
pub const SEL_TOKEN0: [u8; 4] = [0x0d, 0xfe, 0x16, 0x81];
pub const SEL_GET_PAIR: [u8; 4] = [0xe6, 0xa4, 0x39, 0x05];
pub const SEL_BALANCE_OF: [u8; 4] = [0x70, 0xa0, 0x82, 0x31];
pub const SEL_ALLOWANCE: [u8; 4] = [0xdd, 0x62, 0xed, 0x3e];

const BPS: u128 = 10_000;
/// Plain BNB transfer.
pub const CANCEL_GAS: u64 = 21_000;

fn addr(hex: &str) -> Address {
    // The constants above are literals, covered by a test.
    Address::from_hex(hex).unwrap_or(Address::from_bytes([0; 20]))
}

pub fn router() -> Address {
    addr(ROUTER_HEX)
}

pub fn factory() -> Address {
    addr(FACTORY_HEX)
}

pub fn wbnb() -> Address {
    addr(WBNB_HEX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Buy,
    Sell,
    Approve,
    Cancel,
}

/// Everything a transaction carries except nonce, gas price and chain id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub kind: Kind,
    pub to: Address,
    pub value: u128,
    pub data: Vec<u8>,
    pub gas_limit: u64,
}

pub fn word_u(v: u128) -> [u8; 32] {
    Amount(v).to_be_bytes32()
}

pub fn word_a(a: &Address) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[12..].copy_from_slice(a.as_bytes());
    w
}

fn call(sel: [u8; 4], words: &[[u8; 32]]) -> Vec<u8> {
    let mut data = sel.to_vec();
    for w in words {
        data.extend_from_slice(w);
    }
    data
}

/// `selector(address)` or `selector(address, address)` view calls.
pub fn view_call(sel: [u8; 4], args: &[&Address]) -> Vec<u8> {
    call(sel, &args.iter().map(|a| word_a(a)).collect::<Vec<_>>())
}

/// Buys `token` with `spend` wei of BNB; the output always goes to `wallet`.
pub fn buy(
    token: &Address,
    wallet: &Address,
    spend: u128,
    min_out: u128,
    deadline_secs: u64,
    gas_limit: u64,
) -> Draft {
    let words = [
        word_u(min_out),
        word_u(0x80),
        word_a(wallet),
        word_u(u128::from(deadline_secs)),
        word_u(2),
        word_a(&wbnb()),
        word_a(token),
    ];
    Draft {
        kind: Kind::Buy,
        to: router(),
        value: spend,
        data: call(SEL_BUY, &words),
        gas_limit,
    }
}

/// Sells `amount_in` of `token` for BNB sent to `wallet`.
pub fn sell(
    token: &Address,
    wallet: &Address,
    amount_in: u128,
    min_out: u128,
    deadline_secs: u64,
    gas_limit: u64,
) -> Draft {
    let words = [
        word_u(amount_in),
        word_u(min_out),
        word_u(0xa0),
        word_a(wallet),
        word_u(u128::from(deadline_secs)),
        word_u(2),
        word_a(token),
        word_a(&wbnb()),
    ];
    Draft {
        kind: Kind::Sell,
        to: router(),
        value: 0,
        data: call(SEL_SELL, &words),
        gas_limit,
    }
}

/// Approves the router for exactly `amount`, never more.
pub fn approve(token: &Address, amount: u128, gas_limit: u64) -> Draft {
    Draft {
        kind: Kind::Approve,
        to: *token,
        value: 0,
        data: call(SEL_APPROVE, &[word_a(&router()), word_u(amount)]),
        gas_limit,
    }
}

/// Zero-value self-transfer: the only way to free a stuck nonce.
pub fn cancel(wallet: &Address) -> Draft {
    Draft {
        kind: Kind::Cancel,
        to: *wallet,
        value: 0,
        data: Vec::new(),
        gas_limit: CANCEL_GAS,
    }
}

/// What the checker read back out of a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// Buy: wei sent. Sell and approve: token amount.
    pub amount: u128,
    pub min_out: u128,
    pub deadline_secs: u64,
}

fn words(data: &[u8], n: usize) -> Result<Vec<[u8; 32]>, String> {
    if data.len() != 4 + 32 * n {
        return Err(format!(
            "calldata is {} bytes, expected {}",
            data.len(),
            4 + 32 * n
        ));
    }
    Ok(data[4..].as_chunks::<32>().0.to_vec())
}

fn as_addr(w: &[u8; 32]) -> Option<Address> {
    let (head, tail) = w.split_at(12);
    head.iter()
        .all(|b| *b == 0)
        .then(|| <[u8; 20]>::try_from(tail).ok().map(Address::from_bytes))
        .flatten()
}

fn as_u128(w: &[u8; 32]) -> Result<u128, String> {
    Amount::from_be_bytes32(w)
        .map(|a| a.0)
        .map_err(|_| "word does not fit 128 bits".to_owned())
}

/// Refuses anything but the four allowed shapes. `wallet` is the bot's own address and `token` the
/// token the intent trades; nothing in the calldata may differ from them.
pub fn check(d: &Draft, wallet: &Address, token: &Address) -> Result<Decoded, String> {
    if d.kind == Kind::Cancel {
        let ok = d.to == *wallet && d.value == 0 && d.data.is_empty() && d.gas_limit == CANCEL_GAS;
        return if ok {
            Ok(Decoded {
                amount: 0,
                min_out: 0,
                deadline_secs: 0,
            })
        } else {
            Err("a cancel must be an empty zero-value transfer to the wallet itself".into())
        };
    }
    let sel: [u8; 4] = d
        .data
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .ok_or("calldata shorter than a selector")?;
    let (want_to, shape) = match (d.kind, sel) {
        (Kind::Buy, SEL_BUY) => (router(), 7),
        (Kind::Sell, SEL_SELL) => (router(), 8),
        (Kind::Approve, SEL_APPROVE) => (*token, 2),
        _ => {
            return Err(format!(
                "selector 0x{} is not allowed here",
                hex::encode(sel)
            ));
        }
    };
    if d.to != want_to {
        return Err(format!("target {} is not allowed for this call", d.to));
    }
    let w = words(&d.data, shape)?;
    let path_ok = |a: &[u8; 32], b: &[u8; 32], first: &Address, second: &Address| {
        as_addr(a) == Some(*first) && as_addr(b) == Some(*second)
    };
    let deadline =
        |w: &[u8; 32]| u64::try_from(as_u128(w)?).map_err(|_| "deadline too large".to_owned());
    match d.kind {
        Kind::Buy => {
            let ok = d.value > 0
                && as_u128(&w[1])? == 0x80
                && as_addr(&w[2]) == Some(*wallet)
                && as_u128(&w[4])? == 2
                && path_ok(&w[5], &w[6], &wbnb(), token);
            if !ok || as_u128(&w[0])? == 0 {
                return Err("buy must send BNB along a WBNB -> token path to the wallet with a nonzero minimum".into());
            }
            Ok(Decoded {
                amount: d.value,
                min_out: as_u128(&w[0])?,
                deadline_secs: deadline(&w[3])?,
            })
        }
        Kind::Sell => {
            let ok = d.value == 0
                && as_u128(&w[2])? == 0xa0
                && as_addr(&w[3]) == Some(*wallet)
                && as_u128(&w[5])? == 2
                && path_ok(&w[6], &w[7], token, &wbnb());
            if !ok || as_u128(&w[0])? == 0 || as_u128(&w[1])? == 0 {
                return Err(
                    "sell must follow a token -> WBNB path to the wallet with nonzero amounts"
                        .into(),
                );
            }
            Ok(Decoded {
                amount: as_u128(&w[0])?,
                min_out: as_u128(&w[1])?,
                deadline_secs: deadline(&w[4])?,
            })
        }
        _ => {
            if d.value != 0 || as_addr(&w[0]) != Some(router()) || as_u128(&w[1])? == 0 {
                return Err("approve must be for the router and a nonzero exact amount".into());
            }
            Ok(Decoded {
                amount: as_u128(&w[1])?,
                min_out: 0,
                deadline_secs: 0,
            })
        }
    }
}

/// Expected output and the minimum the router must deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quote {
    pub expected_out: u128,
    pub min_out: u128,
}

/// A buy delivers the curve output minus the token's buy tax; a sell first loses the token's sell
/// tax on the way into the pair. The minimum is the expected output less `slippage_bps`, raised to
/// the intent's own `intent_min` when that is stricter, and never zero.
pub fn quote(
    side_is_buy: bool,
    amount_in: u128,
    reserve_in: u128,
    reserve_out: u128,
    tax_bps: u32,
    slippage_bps: u32,
    intent_min: u128,
) -> Result<Quote, String> {
    let math = |e: bot_core::AmountError| e.to_string();
    let expected = if side_is_buy {
        let out =
            amount_out(Amount(amount_in), Amount(reserve_in), Amount(reserve_out)).map_err(math)?;
        after_tax(out, tax_bps).map_err(math)?
    } else {
        let net = after_tax(Amount(amount_in), tax_bps).map_err(math)?;
        amount_out(net, Amount(reserve_in), Amount(reserve_out)).map_err(math)?
    };
    let keep = BPS.saturating_sub(u128::from(slippage_bps));
    let derived = expected.mul_div(keep, BPS).map_err(math)?;
    let min_out = derived.0.max(intent_min);
    if expected.0 == 0 || min_out == 0 {
        return Err("expected output is zero".into());
    }
    Ok(Quote {
        expected_out: expected.0,
        min_out,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::tx::keccak;

    fn sel(sig: &str) -> [u8; 4] {
        keccak(sig.as_bytes())[..4].try_into().unwrap()
    }

    fn a(n: u8) -> Address {
        Address::from_bytes([n; 20])
    }

    #[test]
    fn selectors_are_the_keccak_of_their_signatures() {
        assert_eq!(
            SEL_BUY,
            sel(
                "swapExactETHForTokensSupportingFeeOnTransferTokens(uint256,address[],address,uint256)"
            )
        );
        assert_eq!(
            SEL_SELL,
            sel(
                "swapExactTokensForETHSupportingFeeOnTransferTokens(uint256,uint256,address[],address,uint256)"
            )
        );
        assert_eq!(SEL_APPROVE, sel("approve(address,uint256)"));
        assert_eq!(SEL_GET_RESERVES, sel("getReserves()"));
        assert_eq!(SEL_TOKEN0, sel("token0()"));
        assert_eq!(SEL_GET_PAIR, sel("getPair(address,address)"));
        assert_eq!(SEL_BALANCE_OF, sel("balanceOf(address)"));
        assert_eq!(SEL_ALLOWANCE, sel("allowance(address,address)"));
    }

    #[test]
    fn constants_parse_and_hashes_are_32_bytes() {
        for h in [ROUTER_HEX, FACTORY_HEX, WBNB_HEX] {
            assert!(Address::from_hex(h).is_ok());
        }
        assert_ne!(router(), Address::from_bytes([0; 20]));
        for h in [ROUTER_CODE_HASH, FACTORY_CODE_HASH] {
            assert_eq!(hex::decode(h).unwrap().len(), 32);
        }
    }

    /// Calldata written out by hand from the ABI layout, not produced by the encoder.
    #[test]
    fn approve_calldata_matches_the_abi_layout() {
        let token = a(0xaa);
        let d = approve(&token, 1_000, 70_000);
        let expected = concat!(
            "095ea7b3",
            "00000000000000000000000010ed43c718714eb63d5aa57b78b54704e256024e",
            "00000000000000000000000000000000000000000000000000000000000003e8",
        );
        assert_eq!(hex::encode(&d.data), expected);
        assert_eq!(d.to, token);
    }

    #[test]
    fn buy_calldata_matches_the_abi_layout() {
        let (token, wallet) = (a(0xaa), a(0xbb));
        let d = buy(
            &token,
            &wallet,
            10_000_000_000_000_000,
            5,
            1_700_000_000,
            300_000,
        );
        let expected = concat!(
            "b6f9de95",
            "0000000000000000000000000000000000000000000000000000000000000005",
            "0000000000000000000000000000000000000000000000000000000000000080",
            "000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "000000000000000000000000000000000000000000000000000000006553f100",
            "0000000000000000000000000000000000000000000000000000000000000002",
            "000000000000000000000000bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
            "000000000000000000000000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        assert_eq!(hex::encode(&d.data), expected);
        assert_eq!(d.value, 10_000_000_000_000_000);
    }

    #[test]
    fn sell_calldata_matches_the_abi_layout() {
        let (token, wallet) = (a(0xaa), a(0xbb));
        let d = sell(&token, &wallet, 7, 3, 1_700_000_000, 300_000);
        let expected = concat!(
            "791ac947",
            "0000000000000000000000000000000000000000000000000000000000000007",
            "0000000000000000000000000000000000000000000000000000000000000003",
            "00000000000000000000000000000000000000000000000000000000000000a0",
            "000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "000000000000000000000000000000000000000000000000000000006553f100",
            "0000000000000000000000000000000000000000000000000000000000000002",
            "000000000000000000000000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "000000000000000000000000bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c",
        );
        assert_eq!(hex::encode(&d.data), expected);
    }

    #[test]
    fn the_checker_accepts_what_the_builders_make() {
        let (token, wallet) = (a(0xaa), a(0xbb));
        let b = check(&buy(&token, &wallet, 9, 5, 100, 1), &wallet, &token).unwrap();
        assert_eq!((b.amount, b.min_out, b.deadline_secs), (9, 5, 100));
        let s = check(&sell(&token, &wallet, 7, 3, 100, 1), &wallet, &token).unwrap();
        assert_eq!((s.amount, s.min_out), (7, 3));
        let p = check(&approve(&token, 7, 1), &wallet, &token).unwrap();
        assert_eq!(p.amount, 7);
        check(&cancel(&wallet), &wallet, &token).unwrap();
    }

    #[test]
    fn the_checker_refuses_every_other_recipient_target_and_selector() {
        let (token, wallet, other) = (a(0xaa), a(0xbb), a(0xcc));
        // recipient of the swap is someone else
        assert!(check(&buy(&token, &other, 9, 5, 100, 1), &wallet, &token).is_err());
        assert!(check(&sell(&token, &other, 7, 3, 100, 1), &wallet, &token).is_err());
        // wrong token in the path
        assert!(check(&buy(&other, &wallet, 9, 5, 100, 1), &wallet, &token).is_err());
        // zero minimum output
        assert!(check(&buy(&token, &wallet, 9, 0, 100, 1), &wallet, &token).is_err());
        // approve for a spender that is not the router, or for zero
        let mut p = approve(&token, 7, 1);
        p.data[4 + 12] ^= 1;
        assert!(check(&p, &wallet, &token).is_err());
        assert!(check(&approve(&token, 0, 1), &wallet, &token).is_err());
        // approve sent to a different contract
        let mut p = approve(&token, 7, 1);
        p.to = other;
        assert!(check(&p, &wallet, &token).is_err());
        // swap sent to a contract that is not the router
        let mut b = buy(&token, &wallet, 9, 5, 100, 1);
        b.to = other;
        assert!(check(&b, &wallet, &token).is_err());
        // transfer(address,uint256) is not on the list
        let transfer = Draft {
            kind: Kind::Approve,
            to: token,
            value: 0,
            data: call(
                sel("transfer(address,uint256)"),
                &[word_a(&other), word_u(1)],
            ),
            gas_limit: 1,
        };
        assert!(check(&transfer, &wallet, &token).is_err());
        // a cancel that pays someone, carries value or data
        let mut c = cancel(&wallet);
        c.to = other;
        assert!(check(&c, &wallet, &token).is_err());
        let mut c = cancel(&wallet);
        c.value = 1;
        assert!(check(&c, &wallet, &token).is_err());
        let mut c = cancel(&wallet);
        c.data = vec![1];
        assert!(check(&c, &wallet, &token).is_err());
        // trailing bytes after a valid call
        let mut b = buy(&token, &wallet, 9, 5, 100, 1);
        b.data.push(0);
        assert!(check(&b, &wallet, &token).is_err());
    }

    #[test]
    fn buy_minimum_comes_from_reserves_tax_and_slippage() {
        // 1 BNB into a 100 BNB / 1_000_000 token pool; 10% buy tax; 5% slippage.
        let spend = 1_000_000_000_000_000u128;
        let (rb, rt) = (100 * spend, 1_000_000_000_000_000_000u128);
        let curve = spend * 9975 * rt / (rb * 10_000 + spend * 9975);
        let q = quote(true, spend, rb, rt, 1000, 500, 0).unwrap();
        assert_eq!(q.expected_out, curve * 9000 / 10_000);
        assert_eq!(q.min_out, q.expected_out * 9500 / 10_000);
        // a stricter intent minimum wins; a laxer one does not lower the bound
        let strict = q.min_out + 1;
        assert_eq!(
            quote(true, spend, rb, rt, 1000, 500, strict)
                .unwrap()
                .min_out,
            strict
        );
        assert_eq!(
            quote(true, spend, rb, rt, 1000, 500, 1).unwrap().min_out,
            q.min_out
        );
    }

    #[test]
    fn sell_minimum_applies_the_sell_tax_before_the_curve() {
        let amount = 1_000_000_000_000_000u128;
        let (rt, rb) = (1_000_000_000_000_000_000u128, 10_000_000_000_000_000u128);
        let net = amount * 8000 / 10_000;
        let curve = net * 9975 * rb / (rt * 10_000 + net * 9975);
        let q = quote(false, amount, rt, rb, 2000, 300, 0).unwrap();
        assert_eq!(q.expected_out, curve);
        assert_eq!(q.min_out, curve * 9700 / 10_000);
    }

    #[test]
    fn a_zero_output_quote_is_an_error() {
        assert!(quote(true, 1, 1_000, 0, 0, 0, 0).is_err());
        assert!(quote(true, 0, 1_000, 1_000, 0, 0, 0).is_err());
    }
}
