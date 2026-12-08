# Who gets the money: method

Written on 2026-12-08, before computing any result. Only the structure of the trade records (ids, timestamps) was
checked first, on the two calibration days.

**Question:** when a trade happens on Bitstamp, who ends up ahead: the maker, the taker or the exchange?

## Part 1: the real trades

- **Data:** every recorded trade on BTC/EUR, ETH/EUR, SOL/EUR, XRP/EUR and EUR/USD, 2026-11-10 to 11-22 (13 days).
- **Maker gross** at horizon h = sign × (mid at h − trade price) × quantity; sign is +1 if the maker bought, −1 if
  it sold. **Taker gross** = −maker gross.
- **Horizons:** 1, 10 and 60 s. 10 s is the main one (the README table). All three are reported.
- **Mid at h:** the same rule as the existing markouts: the first valid mid (two-sided, not crossed) at or after
  trade time + h. As a check, also the last valid mid at or before that time.
- **Split of the maker side:** half-spread earned = sign × (mid before − trade price); price move afterwards =
  sign × (mid at h − mid before). They add up to maker gross.
- **Mid before:** the book as it stood before the trade's millisecond. The venue stamps a taker order, its prints and
  the book changes they cause with the same millisecond, so this is also the mid before the order's first print.
- **Left out, and counted by reason:** no taker side; no valid mid before the trade (unsynced, one-sided or crossed
  book); a horizon that runs past the end of the day or across a gap in the recording. A trade is used at all three
  horizons or at none.
- **Reported:** per 10,000 traded (money ÷ value traded, per day) and per day, in quote currency (EUR; USD for
  EUR/USD). Mean ± standard error over the 13 days, each day counting equally.
- **Wording rule:** "makers are ahead" or "takers are ahead" only if the mean is more than 2 SE from zero. There are 15
  market–horizon pairs, so one could pass by luck.

## Fees

Nobody's real fee is visible, so these are scenarios applied to every trade. Source: Bitstamp's fee schedule, "valid
from 09 July 2026" (archived copy of 2026-08-25; the live page needs a browser).

| Scenario | 30-day volume | Crypto pairs, maker / taker | EUR/USD, maker / taker |
|---|---|---:|---:|
| No fees | | 0 / 0 bp | 0 / 0 bp |
| Top public tier | over $1bn | 0 / 3 bp | 0 / 0.6 bp |
| Middle tier | over $1.5m | 6 / 16 bp | 1.2 / 3.2 bp |
| Retail | under $10,000 | 30 / 40 bp | 6 / 8 bp |

Exchange = maker fee + taker fee. The break-even fee of each side is its gross result in bp: the highest fee it could
pay and still be even at that horizon. If it is negative, that side loses even with no fee.

## Part 2: the same split in `race`

- After the results, a table per race: each bot, the takers who hit the bots, the exchange. Same horizons and mid rule.
- `--fee-bps` stays the maker fee; a new `--taker-fee-bps` sets the taker fee. Both default to 0.
- Only fills that reach all three horizons count; the rest are counted as left out.
- Test: at every horizon the rows sum to zero, with and without fees.
- The takers' row mirrors the bots by construction. Only part 1 says anything about real takers.
