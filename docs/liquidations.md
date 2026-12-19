# Liquidations Integration Guide

> **Audience:** Keeper bots, DEX/aggregator integrators, and frontend/backend clients integrating with `LiquidationContract` (`contracts/liquidation-engine`).
> **Contract Reference:** See [liquidation-engine.md](./contracts/liquidation-engine.md) for the complete ABI, error codes, and storage defaults.

---

## 1. Integration Overview

Alien Protocol supports two complementary liquidation flows on `LiquidationContract`:

1. **Sale Flow (`quote_sale` → `open_sale` → `fill_sale` → `get_sale`)** — for integrators that need deterministic pre-trade quotes, explicit slippage bounds (`min_seize_value`, `max_repay_amount`), deadline enforcement, and on-chain sale observability.
2. **Direct Flow (`liquidate`)** — for existing keepers and bots that execute single-transaction liquidations without managing sale IDs.

```mermaid
flowchart LR
    U[Underwater Position<br/>HF < 1.00] --> Q[quote_sale<br/>Read-only quote]
    U --> L[liquidate<br/>Legacy direct path]
    Q --> O[open_sale<br/>Assigns sale_id]
    O --> F[fill_sale<br/>Checks deadline, slippage, auth]
    F --> Obs[get_sale / get_user_sale<br/>Observe Filled record]
    L --> Res[LiquidationResult<br/>Preserved ABI]
```

### Key Units Used in All Examples Below

- **Quote amounts** (`debt`, `collateral_value`, `repaid`, `seized`, `bonus`): `i128` scaled by `PROTOCOL_QUOTE_PRECISION = 10_000_000` (7 decimals; `10_000_000` = `1.0` quote unit).
- **Collateral token amounts**: `i128` scaled by `10^token_decimals` (in the examples below, `token_decimals = 7`, `oracle_price_decimals = 7`, `price = 10_000_000` = `$1.00`).
- **Ratios & health factors**: `BPS_DENOMINATOR = 10_000` (`800` = `8%` bonus, `5_000` = `50%` close factor, `8_000` = `80%` liquidation threshold, `10_000` = `1.00` healthy HF, `11_000` = `1.10` target HF).
- **Timestamps & deadlines**: `u64` Unix seconds compared against `env.ledger().timestamp()`.

---

## 2. Baseline Position Used in Examples

All sample requests below operate on the following underwater position at ledger timestamp `t = 1_000`:

- `user`: `GUSER...`
- `borrow_asset`: `CUSDC...` (7 decimals)
- `collateral_asset`: `CRWA...` (`1_000` tokens = `10_000_000_000` base units, price = `$1.00` = `10_000_000`, `liquidation_threshold_bps = 8_000`)
- `collateral_value`: `10_000_000_000` (`$1,000.00`)
- `debt`: `8_500_000_000` (`$850.00`)
- `health_factor_bps`: `floor(10_000_000_000 * 8_000 / 8_500_000_000) = 9_411` (`0.9411 < 1.00` → liquidatable)
- `calculate_partial_repayment(user)`:
  - Solver targets `HF = 1.10`, then applies the `50%` close-factor cap: `floor(8_500_000_000 * 5_000 / 10_000) = 4_250_000_000` (`$425.00`).
  - Post-liquidation HF is `10_183` (`1.0183 >= 1.00`) and remaining debt is `4_250_000_000` (`>= MIN_REMAINING_DEBT = 10_000_000`), so `repay = 4_250_000_000`.
- `calculate_bonus(4_250_000_000)`: `ceil(4_250_000_000 * 800 / 10_000) = 340_000_000` (`$34.00`).
- `seized_value`: `4_250_000_000 + 340_000_000 = 4_590_000_000` (`$459.00`, i.e. `4_590_000_000` base units of `CRWA...`).

---

## 3. Sample Requests & Results by Route

### 3.1 `quote_sale` (Quote)

Computes a deterministic quote without mutating contract storage.

**Request:**
```json
{
  "method": "quote_sale",
  "args": {
    "user": "GUSER...",
    "max_repay_amount": "5000000000",
    "deadline": 1300
  }
}
```

**Result (`Ok(SaleQuote)`):**
```json
{
  "user": "GUSER...",
  "borrow_asset": "CUSDC...",
  "repay_amount": "4250000000",
  "seized_value": "4590000000",
  "bonus_amount": "340000000",
  "assets": [
    {
      "asset": "CRWA...",
      "amount": "4590000000",
      "value_quote": "4590000000"
    }
  ],
  "quote_timestamp": 1000,
  "oracle_timestamp": 980,
  "deadline": 1300
}
```

---

### 3.2 `open_sale` (Open / Persist Sale Record)

Assigns a monotonic `sale_id` and persists an `Open` sale record. Requires `caller.require_auth()` and `caller != user`.

**Request:**
```json
{
  "method": "open_sale",
  "args": {
    "caller": "GKEEPER_A...",
    "user": "GUSER...",
    "max_repay_amount": "5000000000",
    "deadline": 0
  }
}
```
> Passing `deadline: 0` applies the deployment default `DEFAULT_SALE_TTL_SECS = 300`, setting `deadline = 1000 + 300 = 1300`.

**Result (`Ok(SaleRecord)`):**
```json
{
  "sale_id": 42,
  "status": "Open",
  "quote": {
    "user": "GUSER...",
    "borrow_asset": "CUSDC...",
    "repay_amount": "4250000000",
    "seized_value": "4590000000",
    "bonus_amount": "340000000",
    "assets": [
      {
        "asset": "CRWA...",
        "amount": "4590000000",
        "value_quote": "4590000000"
      }
    ],
    "quote_timestamp": 1000,
    "oracle_timestamp": 980,
    "deadline": 1300
  },
  "created_by": "GKEEPER_A...",
  "created_at": 1000,
  "filled_by": null,
  "filled_at": null
}
```

---

### 3.3 `fill_sale` (Fill)

Executes the sale atomically at ledger timestamp `t = 1_050`. Requires `buyer.require_auth()` and `buyer != user`.

**Request:**
```json
{
  "method": "fill_sale",
  "args": {
    "buyer": "GKEEPER_A...",
    "sale_id": 42,
    "max_repay_amount": "4500000000",
    "min_seize_value": "4500000000",
    "deadline": 1300
  }
}
```

**Result (`Ok(SaleFillResult)`):**
```json
{
  "sale_id": 42,
  "user": "GUSER...",
  "buyer": "GKEEPER_A...",
  "repaid": "4250000000",
  "seized": "4590000000",
  "bonus": "340000000"
}
```

---

### 3.4 `get_sale` and `get_user_sale` (Observe)

Permissionless read routes to inspect sale state by `sale_id` or `user`.

**Request (`get_sale` after fill):**
```json
{
  "method": "get_sale",
  "args": {
    "sale_id": 42
  }
}
```

**Result (`Some(SaleRecord)`):**
```json
{
  "sale_id": 42,
  "status": "Filled",
  "quote": {
    "user": "GUSER...",
    "borrow_asset": "CUSDC...",
    "repay_amount": "4250000000",
    "seized_value": "4590000000",
    "bonus_amount": "340000000",
    "assets": [
      {
        "asset": "CRWA...",
        "amount": "4590000000",
        "value_quote": "4590000000"
      }
    ],
    "quote_timestamp": 1000,
    "oracle_timestamp": 980,
    "deadline": 1300
  },
  "created_by": "GKEEPER_A...",
  "created_at": 1000,
  "filled_by": "GKEEPER_A...",
  "filled_at": 1050
}
```

**Position Without Sale Record (`get_user_sale`):**
```json
{
  "method": "get_user_sale",
  "args": {
    "user": "GUSER_NO_SALE..."
  }
}
```
Returns `null` (`None`) without error.

---

### 3.5 `liquidate` (Legacy Direct ABI — Preserved)

Existing callers continue to invoke `liquidate` directly without opening or referencing a sale record.

**Request:**
```json
{
  "method": "liquidate",
  "args": {
    "liquidator": "GKEEPER_LEGACY...",
    "user": "GUSER...",
    "max_repay_amount": "5000000000"
  }
}
```

**Result (`Ok(LiquidationResult)`):**
```json
{
  "user": "GUSER...",
  "repaid": "4250000000",
  "seized": "4590000000",
  "bonus": "340000000"
}
```

If `sale_id = 42` was `Open` when `liquidate` ran, `liquidate` settles the position and marks `sale_id = 42` as `Cancelled` so no stale fill can execute afterward.

---

## 4. Failure & Edge-Case Examples

### 4.1 Stale-Quote / Expired Deadline Example

Suppose `sale_id = 42` was opened at `t = 1_000` with `quote.deadline = 1_300` and `oracle_timestamp = 980`.

**Case A — Caller submits after deadline (`t = 1_350`):**
```json
{
  "method": "fill_sale",
  "args": {
    "buyer": "GKEEPER_B...",
    "sale_id": 42,
    "max_repay_amount": "4500000000",
    "min_seize_value": "4500000000",
    "deadline": 1400
  }
}
```
**Result:** `Err(EngineError::SaleExpired)` (error code `13`), because `env.ledger().timestamp()` (`1_350`) exceeds `record.quote.deadline` (`1_300`). No token transfers occur.

**Case B — Oracle price snapshot is older than `max_quote_age_secs` (`300`s) at `t = 1_290` (`oracle_timestamp = 900`, age `390`s > `300`s):**
**Result:** `Err(EngineError::StaleQuote)` (error code `15`). The integrator must call `quote_sale` / `open_sale` again after the oracle updates.

---

### 4.2 Already-Filled Example

Keeper A filled `sale_id = 42` at `t = 1_050`. At `t = 1_055`, Keeper B submits `fill_sale` for the same `sale_id`:

**Request:**
```json
{
  "method": "fill_sale",
  "args": {
    "buyer": "GKEEPER_B...",
    "sale_id": 42,
    "max_repay_amount": "4500000000",
    "min_seize_value": "4500000000",
    "deadline": 1300
  }
}
```

**Result:** `Err(EngineError::SaleAlreadyFilled)` (error code `14`).
Keeper B can confirm via `get_sale(42)` that `status == "Filled"`, `filled_by == "GKEEPER_A..."`, and `filled_at == 1050`.

---

### 4.3 Other Common Guard Failures

| Condition | Returned Error | Code |
|---|---|---|
| `buyer == user` or `liquidator == user` | `EngineError::Unauthorized` | `3` |
| `vault.is_operation_paused(Liquidation) == true` | `EngineError::VaultPaused` | `10` |
| `pool.is_operation_paused(Repay) == true` | `EngineError::PoolPaused` | `11` |
| `sale_id` does not exist in storage | `EngineError::SaleNotFound` | `12` |
| `seized_value < min_seize_value` or `repay > max_repay_amount` | `EngineError::SlippageExceeded` | `16` |
| `open_sale` called while user has an active `Open` sale | `EngineError::SaleAlreadyOpen` | `17` |

---

## 5. Compatibility Checklist for Integrators

- **Existing `liquidate` callers:** No ABI or payload changes required. Continue calling `liquidate(liquidator, user, max_repay_amount)`.
- **New sale-aware callers:** Always pass explicit `max_repay_amount`, `min_seize_value`, and `deadline` to `fill_sale`, and handle `SaleExpired` (`13`), `SaleAlreadyFilled` (`14`), and `StaleQuote` (`15`) by re-quoting or observing `get_user_sale`.
- **Positions without sale records:** Expect `get_user_sale(user)` and `get_sale(sale_id)` to return `None`; treat `None` as "no active sale record" rather than an error.
