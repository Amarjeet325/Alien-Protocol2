# Liquidations Integration & Operator Guide

> **Audience:** Protocol operators, keeper bots, collateral buyers, lenders, and frontend/backend integrators interacting with `LiquidationContract` (`contracts/liquidation-engine`).
> **Contract Reference:** See [liquidation-engine.md](./contracts/liquidation-engine.md) for the complete ABI, error codes, and storage defaults.
> **Architecture:** See [arch.md](./arch.md#10-liquidation-engine) for system-wide risk and worker architecture.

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

---

## 6. Operator & Lifecycle Runbook

### 6.1 Contract Configuration & Wiring

Before any liquidation route can execute, the protocol operator must initialize and wire the four core contracts with distinct addresses:

1. **Deploy & Initialize `OracleContract` (`oracle-adapter`):**
   - `initialize(admin, staleness_threshold)` (e.g. `3_600` seconds).
   - Authorize feeders (`add_authorized_feeder(feeder)`) or publish prices as `admin` via `set_price(caller, asset, price, timestamp)`.
2. **Deploy & Initialize `VaultContract` (`collateral-vault`):**
   - `initialize(admin, lending_pool, oracle, liquidation_engine)`.
   - Register supported collateral assets (`add_supported_asset(asset)`) and risk parameters (`set_asset_config(asset, token_decimals, oracle_price_decimals, max_ltv_bps, liquidation_threshold_bps)`).
3. **Deploy & Initialize `PoolContract` (`lending-pool`):**
   - `initialize(admin, vault, oracle, borrow_asset, interest_rate_bps)` (e.g. `borrow_asset = USDC`, `800` bps = 8% APR).
4. **Deploy & Initialize `LiquidationContract` (`liquidation-engine`):**
   - `initialize(admin, vault, pool, oracle)` — enforces all four addresses are distinct (`EngineError::InvalidAddress = 5`).
   - Confirm `vault.get_liquidation_engine() == Some(engine_id)` (or update via `vault.set_liquidation_engine(engine_id)`).
5. **Operator Maintenance & Circuit Breakers:**
   - Update dependencies with `set_admin`, `set_vault`, `set_pool`, or `set_oracle` (admin auth required).
   - Pause/unpause liquidations on the vault (`VaultPauseFlag::Liquidation` → `EngineError::VaultPaused = 10`) or repayments on the pool (`PoolPauseFlag::Repay` → `EngineError::PoolPaused = 11`).

### 6.2 Issuer, Feeder & Liquidator Eligibility

| Role | Eligibility & On-Chain Checks |
|---|---|
| **Liquidator / Buyer** | **Permissionless.** Any address `caller != user` (`liquidate`, `open_sale`, `fill_sale`) may participate, provided it signs (`require_auth()`) and holds sufficient `borrow_asset` (USDC) balance. Self-liquidation (`caller == user`) is rejected with `EngineError::Unauthorized` (`3`). |
| **Registered Engine** | `LiquidationContract` must match `vault.get_liquidation_engine()`; otherwise `liquidate` and `fill_sale` fail with `EngineError::Unauthorized` (`3`). |
| **Collateral Issuer / Asset** | Only assets allowlisted on `VaultContract` (`add_supported_asset`) can back positions. `LiquidationContract` reads `vault.get_asset_config(asset)` for decimal scaling and `liquidation_threshold_bps`. |
| **Oracle Feeder** | Only `admin` or addresses registered via `oracle.add_authorized_feeder` can push prices via `oracle.set_price`. |

### 6.3 Quote Discovery & Auction Timing

- **On-chain Quote Discovery (Released ABI):**
  1. Poll `engine.is_liquidatable(user)` (returns `true` iff `debt > 0` and `hf_bps < 10_000`).
  2. Call `engine.calculate_partial_repayment(user)` to compute the exact solver repayment `R` (targeting `HF = 1.10`, capped by `50%` close factor, with unsafe-HF and `MIN_REMAINING_DEBT` dust fallbacks).
  3. Call `engine.calculate_bonus(repay)` to compute the `8%` (`800` bps) ceiling-rounded bonus.
- **Sale Interface Discovery & Timing:**
  - `quote_sale(user, max_repay_amount, deadline)` returns a read-only `SaleQuote` with `assets`, `repay_amount`, `seized_value`, `bonus_amount`, `quote_timestamp`, and `oracle_timestamp`.
  - `open_sale(caller, user, max_repay_amount, deadline)` persists a `SaleRecord` (`status = Open`). Passing `deadline == 0` applies `DEFAULT_SALE_TTL_SECS = 300` seconds.
  - `fill_sale` enforces both the caller's transaction `deadline` and `record.quote.deadline`, as well as `MaxQuoteAgeSecs = 300` on oracle prices.

### 6.4 Direct Buys (`liquidate`), Expiry & Unsold Debt

- **Direct Buy (`liquidate`):** Keepers and buyers can bypass `open_sale` and execute `liquidate(liquidator, user, max_repay_amount)` directly in a single atomic transaction. If an `Open` sale exists for `user`, `liquidate` supersedes/cancels it so legacy keepers are never blocked.
- **Expiry (`SaleExpired = 13` / `StaleQuote = 15`):** If `now > deadline` or the oracle snapshot ages past `max_quote_age_secs`, `fill_sale` reverts without moving funds. Any keeper can re-quote or call `liquidate` directly.
- **Unsold / Remaining Debt:**
  - **Partial liquidation:** Repaying up to the `50%` close factor leaves remaining debt (`>= MIN_REMAINING_DEBT`) with `HF >= 10_000` (`1.00`), keeping the borrower's remaining position healthy.
  - **Full close fallback:** If a `50%` repay would still leave `HF < 10_000` or remaining debt `< MIN_REMAINING_DEBT` (`1.0` quote unit), `calculate_partial_repayment` returns `100%` of `debt` so no uncloseable dust remains.
  - **Under-collateralized positions:** If total collateral value cannot cover `repay + bonus`, `liquidate` reverts atomically with `EngineError::InvalidAmount` (`6`), committing no partial seizure.

---

## 7. Collateral Resale vs. Pool USDC Settlement

Lenders, liquidators, and RWA collateral buyers interact with two distinct asset flows during a liquidation:

1. **How the Pool Receives USDC (Debt Settlement):**
   - The liquidator/buyer supplies `repay` units of `borrow_asset` (USDC).
   - `LiquidationContract` pulls `repay` from `liquidator` (`token::transfer`) and calls `PoolContract::repay_for(engine, user, borrow_asset, repay)`.
   - `PoolContract` transfers USDC into its own custody and reduces `user`'s debt (**accrued interest first, then principal**), restoring pool liquidity for lenders.
2. **How the Liquidator Resells Collateral (RWA Realization):**
   - `LiquidationContract` computes `seized_value = repay + bonus` (where `bonus = ceil(repay * 800 / 10_000)` = 8%).
   - Iterating `user`'s collateral basket in **greedy largest-first** order, it calls `VaultContract::seize_collateral(engine, user, asset, seize_amount)` and transfers the seized collateral tokens from `engine` to `liquidator`.
   - The liquidator now holds the RWA collateral tokens directly and can resell them on a Stellar DEX / Soroban AMM or redeem them through the asset issuer to convert the seized collateral (plus the 8% bonus) back into USDC.

```mermaid
sequenceDiagram
    autonumber
    participant L as Liquidator / Buyer
    participant LE as LiquidationContract
    participant P as LendingPool (USDC)
    participant V as CollateralVault (RWA)
    participant M as Secondary Market / Issuer

    L->>LE: liquidate(liquidator, user, max_repay)
    LE->>L: pull repay USDC
    LE->>P: transfer repay USDC & repay_for(engine, user, USDC, repay)
    Note over P: Pool receives USDC;<br/>interest then principal reduced
    LE->>V: seize_collateral(engine, user, RWA, seize_amount)
    V-->>LE: transfer RWA tokens (repay + 8% bonus)
    LE-->>L: transfer RWA tokens to liquidator
    L->>M: resell / redeem RWA tokens for USDC
    M-->>L: USDC proceeds (repay + up to 8% spread)
```

---

## 8. Verified Local WASM Fixture Examples, Events & Balance Checks

All routes below are exercised against the compiled `wasm32v1-none` release artifacts in [contracts/liquidation-engine/src/tests/test_wasm.rs](../contracts/liquidation-engine/src/tests/test_wasm.rs) without an external quote service:

```bash
cargo build --locked -p collateral-vault -p lending-pool -p liquidation-engine -p oracle-adapter --target wasm32v1-none --release
cargo test --locked -p liquidation-engine --lib tests::test_wasm
```

### 8.1 Successful Partial & Full Fill (Events + Balances)

From `test_wasm_liquidate_partial_and_full_routes_with_deterministic_liquidity`:

- **Initial Position:** `100` collateral tokens (`1_000_000_000` base units) @ `$0.60` (`6_000_000`) = `$600.00` collateral, `$500.00` (`500_000_000`) USDC debt, `HF = 9_600` bps (`0.96`).
- **Step 1 — Partial Fill (`liquidate(liquidator, user, i128::MAX)`):**
  - **Returned `LiquidationResult`:** `repaid = 250_000_000` (`$250.00`), `bonus = 20_000_000` (`$20.00`), `seized = 270_000_000` (`$270.00`).
  - **Emitted Events:**
    - `PoolContract::Repaid { user, asset: borrow_token, amount: 250_000_000, interest_paid: 0, principal_paid: 250_000_000 }`
    - `VaultContract::CollateralSeized { user, asset: collateral_token, amount: 450_000_000, liquidation_engine }`
    - `LiquidationContract::Liquidated { user, liquidator, repaid: 250_000_000, seized: 270_000_000, bonus: 20_000_000 }`
  - **Balance Checks:**
    - `pool.get_user_debt(user)`: `500_000_000` → `250_000_000` (`-$250.00`).
    - `borrow_client.balance(pool_id)`: `0` → `250_000_000` (`+$250.00` USDC received by pool).
    - `collateral_client.balance(liquidator)`: `0` → `450_000_000` (`45` tokens @ `$0.60` = `$270.00`).
- **Step 2 — Full Close (`liquidate(liquidator, user, i128::MAX)` after further price drop to `$0.40`):**
  - **Returned `LiquidationResult`:** `repaid = 250_000_000`, `bonus = 20_000_000`, `seized = 270_000_000`.
  - **Balance Check:** `pool.get_user_debt(user)` → `0` (position fully closed).

### 8.2 Failed Route Followed by Direct Purchase (`liquidate`)

From `test_wasm_out_of_bounds_lots_and_paths_rejected_predictably`:

1. **Failed Route (Paused Vault):**
   - `vault.set_operation_paused(VaultPauseFlag::Liquidation, true)`
   - `engine.try_liquidate(liquidator, user, 100_000_000)` → `Err(Ok(EngineError::VaultPaused))` (`#10`).
   - **Balance & Event Check:** No `Liquidated`, `Repaid`, or `CollateralSeized` events are emitted; `pool.get_user_debt(user)` and `borrow_client.balance(liquidator)` remain unchanged.
2. **Recovery via Direct Purchase:**
   - Operator unpauses `VaultPauseFlag::Liquidation` (`false`).
   - Caller invokes `engine.liquidate(liquidator, user, i128::MAX)` directly.
   - **Result:** Succeeds atomically with `Liquidated { user, liquidator, repaid, seized, bonus }`, pool USDC balance increases by `repaid`, and liquidator receives `seized` collateral tokens.
