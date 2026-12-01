//! Off-chain replica of the on-chain Deriverse swap matching (AMM curve +
//! orderbook). This is a program-faithful *primitive*: the jupiter-core-rs
//! `Amm` adapter calls [`quote`] to price an exact-in swap. Mirrors the
//! program's fill logic line-for-line.

use drv_models::{
    constants::SWAP_FEE_RATE,
    state::{
        instrument::InstrAccountHeader,
        masks::instr_mask::{InstrFlag, SimpleInstrMask},
        types::{CappedI64, OrderSide},
    },
};
use solana_pubkey::Pubkey;

use crate::amm::DeriverseAmm;
use crate::helper::CappedNumber;
use crate::instrument::OffChainInstrAccountHeader;
use crate::order_book::OrderBook;
use crate::{DeriverseError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeriverseQuote {
    pub in_amount: u64,
    pub out_amount: u64,
}

/// Quote an exact-in swap. `input_mint` is the mint the user pays in; the
/// direction (buy asset with currency vs sell asset for currency) is inferred
/// by comparing it to the currency (`b`) token state address. Returns
/// `InsufficientLiquidity` when no executable liquidity exists at the bounded
/// price (the matching loop leaves both client ledgers at zero), or when the
/// computed signed in/out amounts are non-positive.
//
// The matching loop mirrors the on-chain fill: it writes `amm.a_tokens` /
// `amm.b_tokens` on every iteration including the final one before `break`,
// where the write is dead. Kept verbatim for program parity.
#[allow(unused_assignments)]
pub fn quote(
    instr_header: &InstrAccountHeader,
    b_token_state_address: &Pubkey,
    order_book: &OrderBook,
    amm: &DeriverseAmm,
    fee_rate_factor: f64,
    input_mint: &Pubkey,
    amount: u64,
) -> Result<DeriverseQuote> {
    let mut amm = amm.clone();

    let buy = (*b_token_state_address) == (*input_mint);

    let px = instr_header.market_px();

    let price = {
        let max_diff = if instr_header.mask.get_flag(InstrFlag::SimilarAssets) {
            px >> 4
        } else {
            px >> 3
        };

        if buy { px + max_diff } else { px - max_diff }
    };

    let fee_rate = if instr_header.mask.get_flag(InstrFlag::FixedFees) {
        instr_header.fixed_fee_rate
    } else if instr_header.mask.get_flag(InstrFlag::ZeroFees) {
        0.0
    } else {
        instr_header.day_volatility * fee_rate_factor
    };

    let swap_fee_rate = if instr_header.mask.get_flag(InstrFlag::ZeroFees) {
        0.0
    } else {
        SWAP_FEE_RATE
    };

    let mut client_tokens = CappedI64::new(0);
    let mut client_mints = CappedI64::new(0);
    let mut swap_fees = CappedI64::new(0);
    let mut total_fees = CappedI64::new(0);

    let input_amount = CappedI64::new_checked(amount as i64)?;

    if buy && (price > px || order_book.cross(price, OrderSide::Ask)) {
        let input_sum = CappedI64::new_checked(
            (input_amount.value as f64 / (1.0 + fee_rate + swap_fee_rate)) as i64,
        )?;

        if swap_fee_rate > 0.0 {
            swap_fees = CappedI64::new((input_sum.value as f64 * swap_fee_rate) as i64);
        }

        let estimated_fees = (input_amount.sub(input_sum).sub(swap_fees)).max(0.into());

        let mut remaining_sum = input_sum;
        let mut qty = CappedI64::new(0);
        let mut amm_px;
        let traded_qty;
        let traded_mints;
        let mut next_amm_px;

        let mut lines = order_book.iter_asks();
        let mut exhausted = false;

        loop {
            let line = lines.next();

            amm_px = amm.get_reversed_amm_px(remaining_sum)?;

            if line.is_none() {
                if DeriverseAmm::partial_fill(amm_px, price, OrderSide::Ask) {
                    exhausted = true;
                    traded_mints = amm.get_reversed_amm_sum(price)?.min(remaining_sum);
                    traded_qty = amm.get_reversed_amm_qty(traded_mints)?;

                    if traded_qty == 0 || traded_mints == 0 {
                        break;
                    }
                } else {
                    traded_qty = amm.get_reversed_amm_qty(remaining_sum)?;
                    if traded_qty == 0 {
                        break;
                    }
                    traded_mints = remaining_sum;
                }
                remaining_sum = remaining_sum.sub(traded_mints);

                qty = qty.checked_add_capped(traded_qty)?;
                amm.a_tokens = amm.a_tokens.checked_sub_capped(traded_qty)?;
                amm.b_tokens = amm.b_tokens.checked_add_capped(traded_mints)?;

                total_fees =
                    total_fees.checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;

                break;
            }

            if let Some((_, line)) = line {
                let line_sum = order_book.line_sum(&line, OrderSide::Ask, remaining_sum)?;

                // Proff of assumption - remaining_qty <= line_qty if remaining_sum <= line_sum
                // remaining_qty =
                //     remaining_sum * amm.df / line.price;
                //
                // line_sum = line_qty * line_price / amm.df
                // line_qty = line_sum * amm.df / line.price

                if remaining_sum <= line_sum {
                    if DeriverseAmm::last_line(amm_px, line.price, OrderSide::Ask) {
                        if DeriverseAmm::partial_fill(amm_px, price, OrderSide::Ask) {
                            traded_mints = amm.get_reversed_amm_sum(price)?.min(remaining_sum);
                            traded_qty = amm.get_reversed_amm_qty(traded_mints)?;
                            if traded_qty == 0 || traded_mints == 0 {
                                break;
                            }
                        } else {
                            traded_qty = amm.get_reversed_amm_qty(remaining_sum)?;
                            if traded_qty == 0 {
                                break;
                            }
                            traded_mints = remaining_sum;
                        }
                        remaining_sum = remaining_sum.sub(traded_mints);

                        qty = qty.checked_add_capped(traded_qty)?;

                        amm.a_tokens = amm.a_tokens.checked_sub_capped(traded_qty)?;
                        amm.b_tokens = amm.b_tokens.checked_add_capped(traded_mints)?;
                    } else if DeriverseAmm::line_is_unreachable(price, line.price, OrderSide::Ask) {
                        traded_mints = amm.get_reversed_amm_sum(price)?.min(remaining_sum);
                        traded_qty = amm.get_reversed_amm_qty(traded_mints)?;
                        if traded_qty == 0 || traded_mints == 0 {
                            break;
                        }

                        remaining_sum = remaining_sum.sub(traded_mints);
                        qty = qty.checked_add_capped(traded_qty)?;

                        amm.a_tokens = amm.a_tokens.checked_sub_capped(traded_qty)?;
                        amm.b_tokens = amm.b_tokens.checked_add_capped(traded_mints)?;
                    } else {
                        traded_mints = amm.get_reversed_amm_sum(line.price)?.min(remaining_sum);
                        traded_qty = amm.get_reversed_amm_qty(traded_mints)?;
                        if traded_qty != 0 && traded_mints != 0 {
                            remaining_sum = remaining_sum.sub(traded_mints);
                            qty = qty.checked_add_capped(traded_qty)?;

                            amm.a_tokens = amm.a_tokens.checked_sub_capped(traded_qty)?;
                            amm.b_tokens = amm.b_tokens.checked_add_capped(traded_mints)?;
                        }
                        if remaining_sum > 0 {
                            let (traded_qty, _, traded_fees) = order_book.reversed_fill(
                                &line,
                                remaining_sum,
                                fee_rate,
                                OrderSide::Ask,
                            )?;

                            qty = qty.checked_add_capped(traded_qty)?;

                            total_fees = total_fees.checked_add_capped(traded_fees)?;
                            remaining_sum = CappedI64::new(0);
                        }
                    }
                    if traded_qty != 0 && traded_mints != 0 {
                        total_fees = total_fees
                            .checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;
                    }

                    break;
                }

                next_amm_px = amm.get_reversed_amm_px(remaining_sum.sub(line_sum))?;
                if DeriverseAmm::cover_line(next_amm_px, price, line.price, OrderSide::Ask) {
                    //let init_qty =
                    //    (remaining_sum as f64 * self.amm.df / line.price as f64) as i64;

                    //let (traded_qty, traded_sum, traded_fees) =
                    //order_book
                    //    .fill(&line, init_qty, fee_rate, OrderSide::Ask)?;
                    let (traded_qty, traded_sum, traded_fees) =
                        order_book.reversed_fill(&line, remaining_sum, fee_rate, OrderSide::Ask)?;

                    qty = qty.checked_add_capped(traded_qty)?;

                    total_fees = total_fees.checked_add_capped(traded_fees)?;

                    remaining_sum = remaining_sum.sub(traded_sum);
                    continue;
                }

                traded_mints = amm
                    .get_reversed_amm_sum(line.price.min(price))?
                    .min(remaining_sum);

                traded_qty = amm.get_reversed_amm_qty(traded_mints)?;

                if traded_qty != 0 && traded_mints != 0 {
                    remaining_sum = remaining_sum.sub(traded_mints);
                    qty = qty.checked_add_capped(traded_qty)?;

                    amm.a_tokens = amm.a_tokens.checked_sub_capped(traded_qty)?;
                    amm.b_tokens = amm.b_tokens.checked_add_capped(traded_mints)?;

                    total_fees = total_fees
                        .checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;
                }

                if DeriverseAmm::cover_line(amm_px, price, line.price, OrderSide::Ask) {
                    let (traded_qty, traded_sum, traded_fees) =
                        order_book.reversed_fill(&line, remaining_sum, fee_rate, OrderSide::Ask)?;

                    qty = qty.checked_add_capped(traded_qty)?;

                    total_fees = total_fees.checked_add_capped(traded_fees)?;
                    remaining_sum = remaining_sum.sub(traded_sum);

                    if remaining_sum > 0 && amm_px <= price {
                        remaining_sum = CappedI64::new(0);
                    }
                }

                break;
            }
        }

        client_tokens = client_tokens.checked_add_capped(qty)?;

        if remaining_sum == 1 {
            if estimated_fees > 0 {
                total_fees = estimated_fees.checked_add_capped(1)?;
            } else {
                remaining_sum = CappedI64::new(0);
            }
        } else if remaining_sum == 0 {
            total_fees = estimated_fees;
        }

        let traded_sum = input_sum.sub(remaining_sum);

        let protocol_estimated_fees = CappedI64::new((traded_sum.value as f64 * fee_rate) as i64);
        total_fees = total_fees.max(protocol_estimated_fees);

        if remaining_sum > 1 {
            if exhausted && fee_rate > 0.0 {
                total_fees = total_fees.checked_add_capped(1)?;
            }
            if swap_fee_rate > 0.0 {
                swap_fees =
                    CappedI64::new_checked((traded_sum.value as f64 * swap_fee_rate) as i64 + 1)?;
            }
        }

        client_mints =
            client_mints.checked_sub_capped(traded_sum.add(total_fees).add(swap_fees))?;
    } else if !buy && (price < px || order_book.cross(price, OrderSide::Bid)) {
        let mut remaining_qty = input_amount;
        let mut sum = CappedI64::new(0);
        let mut total_fees = CappedI64::new(0);
        let mut amm_px;
        let traded_qty;
        let traded_mints;
        let mut next_amm_px;

        let mut lines = order_book.iter_bids();

        loop {
            let line = lines.next();

            amm_px = amm.get_amm_px(remaining_qty, OrderSide::Bid)?;

            if line.is_none() {
                if DeriverseAmm::partial_fill(amm_px, price, OrderSide::Bid) {
                    traded_qty = amm.get_amm_qty(price, OrderSide::Bid)?;
                    traded_mints = amm.get_amm_sum(traded_qty, OrderSide::Bid)?;
                    if traded_qty == 0 || traded_mints == 0 {
                        break;
                    }
                } else {
                    traded_mints = amm.get_amm_sum(remaining_qty, OrderSide::Bid)?;
                    if traded_mints == 0 {
                        break;
                    }
                    traded_qty = remaining_qty;
                }

                remaining_qty = remaining_qty.sub(traded_qty);
                sum = sum.checked_add_capped(traded_mints)?;
                amm.a_tokens = amm.a_tokens.checked_add_capped(traded_qty)?;
                amm.b_tokens = amm.b_tokens.checked_sub_capped(traded_mints)?;

                total_fees =
                    total_fees.checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;

                break;
            }

            if let Some((_, line)) = line {
                if remaining_qty <= line.qty {
                    if DeriverseAmm::last_line(amm_px, line.price, OrderSide::Bid) {
                        if DeriverseAmm::partial_fill(amm_px, price, OrderSide::Bid) {
                            traded_qty = amm.get_amm_qty(price, OrderSide::Bid)?;
                            traded_mints = amm.get_amm_sum(traded_qty, OrderSide::Bid)?;
                            if traded_qty == 0 || traded_mints == 0 {
                                break;
                            }
                        } else {
                            traded_mints = amm.get_amm_sum(remaining_qty, OrderSide::Bid)?;
                            if traded_mints == 0 {
                                break;
                            }
                            traded_qty = remaining_qty;
                        }

                        remaining_qty = remaining_qty.sub(traded_qty);

                        sum = sum.checked_add_capped(traded_mints)?;
                        amm.a_tokens = amm.a_tokens.checked_add_capped(traded_qty)?;
                        amm.b_tokens = amm.b_tokens.checked_sub_capped(traded_mints)?;
                    } else if DeriverseAmm::line_is_unreachable(price, line.price, OrderSide::Bid) {
                        traded_qty = amm.get_amm_qty(price, OrderSide::Bid)?;
                        traded_mints = amm.get_amm_sum(traded_qty, OrderSide::Bid)?;
                        if traded_qty == 0 || traded_mints == 0 {
                            break;
                        }
                        remaining_qty = remaining_qty.sub(traded_qty);
                        sum = sum.checked_add_capped(traded_mints)?;
                        amm.a_tokens = amm.a_tokens.checked_add_capped(traded_qty)?;
                        amm.b_tokens = amm.b_tokens.checked_sub_capped(traded_mints)?;
                    } else {
                        traded_qty = amm.get_amm_qty(line.price, OrderSide::Bid)?;
                        traded_mints = amm.get_amm_sum(traded_qty, OrderSide::Bid)?;

                        if traded_qty != 0 && traded_mints != 0 {
                            remaining_qty = remaining_qty.sub(traded_qty);

                            sum = sum.checked_add_capped(traded_mints)?;
                            amm.a_tokens = amm.a_tokens.checked_add_capped(traded_qty)?;
                            amm.b_tokens = amm.b_tokens.checked_sub_capped(traded_mints)?;
                        }

                        if remaining_qty > 0 {
                            let (traded_qty, traded_sum, traded_fees) =
                                order_book.fill(&line, remaining_qty, fee_rate, OrderSide::Bid)?;

                            total_fees = total_fees.checked_add_capped(traded_fees)?;
                            sum = sum.checked_add_capped(traded_sum)?;

                            remaining_qty = remaining_qty.sub(traded_qty);
                        }
                    }

                    if traded_mints != 0 && traded_qty != 0 {
                        total_fees = total_fees
                            .checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;
                    }
                    break;
                }

                next_amm_px = amm.get_amm_px(remaining_qty.sub(line.qty), OrderSide::Bid)?;

                if DeriverseAmm::cover_line(next_amm_px, price, line.price, OrderSide::Bid) {
                    let (traded_qty, traded_sum, traded_fees) =
                        order_book.fill(&line, remaining_qty, fee_rate, OrderSide::Bid)?;

                    total_fees = total_fees.checked_add_capped(traded_fees)?;
                    sum = sum.checked_add_capped(traded_sum)?;

                    remaining_qty = remaining_qty.sub(traded_qty);

                    continue;
                }

                traded_qty = amm
                    .get_amm_qty(line.price.max(price), OrderSide::Bid)?
                    .min(remaining_qty);
                traded_mints = amm.get_amm_sum(traded_qty, OrderSide::Bid)?;

                if traded_qty != 0 && traded_mints != 0 {
                    remaining_qty = remaining_qty.sub(traded_qty);

                    sum = sum.checked_add_capped(traded_mints)?;
                    amm.a_tokens = amm.a_tokens.checked_add_capped(traded_qty)?;
                    amm.b_tokens = amm.b_tokens.checked_sub_capped(traded_mints)?;

                    total_fees = total_fees
                        .checked_add_capped((traded_mints.value as f64 * fee_rate) as i64)?;
                }

                if DeriverseAmm::cover_line(amm_px, price, line.price, OrderSide::Bid) {
                    let (traded_qty, traded_sum, traded_fees) =
                        order_book.fill(&line, remaining_qty, fee_rate, OrderSide::Bid)?;

                    total_fees = total_fees.checked_add_capped(traded_fees)?;
                    sum = sum.checked_add_capped(traded_sum)?;

                    remaining_qty = remaining_qty.sub(traded_qty);
                }
            }

            break;
        }
        client_tokens = client_tokens.checked_sub_capped(input_amount.sub(remaining_qty))?;
        client_mints = client_mints.checked_add_capped(sum)?;

        if swap_fee_rate > 0.0 {
            swap_fees = CappedI64::new_checked((sum.value as f64 * swap_fee_rate) as i64)?;
        }

        client_mints = client_mints.checked_sub_capped(total_fees.add(swap_fees))?;
    }

    // Circuit breaker: the matching loop above only fills when the price
    // condition is met (book cross / AMM price favorable). If neither branch
    // ran, both ledgers are still zero. We also require strictly-positive
    // signed in/out so a non-positive value never wraps when cast to u64.
    let (in_signed, out_signed) = if buy {
        (-client_mints.value, client_tokens.value)
    } else {
        (-client_tokens.value, client_mints.value)
    };

    if in_signed <= 0 || out_signed <= 0 {
        return Err(DeriverseError::Custom(
            "Deriverse: no executable liquidity at quote price".to_string(),
        ));
    }

    Ok(DeriverseQuote {
        in_amount: in_signed as u64,
        out_amount: out_signed as u64,
    })
}
