# Liquidation Engine Contract Specification

> **Contract crate:** `contracts/liquidation-engine` (`LiquidationContract`)
> **Shared constants & types:** `contracts/shared`
> **Operator & Integration Guide:** See [docs/liquidations.md](../liquidations.md) for configuration, issuer/liquidator eligibility, collateral resale vs. pool USDC settlement, and verified local WASM fixture examples (`contracts/liquidation-engine/src/tests/test_wasm.rs`).
> **Scope:** Authoritative ABI reference for the currently deployed `LiquidationContract` entry points, the Liquidation Sale Interface specification (`quote_sale`, `open_sale`, `fill_sale`, `get_sale`, `get_user_sale`), backward-compatibility guarantees for `liquidate`, and defaults for existing deployments.

---

## 1. Overview & Architecture

`LiquidationContract` coordinates unhealthy-position liquidations across three protocol contracts:

- **`collateral-vault` (`VaultClient`)** — holds user collateral positions, computes health factors (`get_health_factor`) and collateral values (`get_collateral_value`), enforces `VaultPauseFlag::Liquidation`, and executes `seize_collateral` exclusively for the registered `liquidation_engine`.
- **`lending-pool` (`PoolClient`)** — tracks accrued user debt (`get_user_debt`), exposes `get_borrow_asset`, enforces `PoolPauseFlag::Repay`, and accepts debt repayments via `repay_for`.
- **`oracle-adapter` (`OracleClient`)** — supplies `PriceData { price, timestamp, write_timestamp }` via `get_price` / `get_price_or_fail`.

### Execution Paths

Integrators have two supported settlement paths:

1. **Sale Interface (`quote_sale` → `open_sale` → `fill_sale` → `get_sale`)** — deterministic quoting, explicit slippage bounds, deadline-enforced fills, and observable sale records.
2. **Legacy Direct Path (`liquidate`)** — single-transaction instant liquidation preserved for all existing callers and keepers.

```mermaid
sequenceDiagram
    autonumber
    participant K as Keeper / Integrator
    participant LE as LiquidationContract
    participant O as OracleAdapter
    participant P as LendingPool
    participant V as CollateralVault

    rect rgb(240, 248, 255)
        note over K,V: Sale Interface Flow (Quote → Open → Fill → Observe)
        K->>LE: quote_sale(user, max_repay_amount, deadline)
        LE->>P: get_user_debt(user)
        LE->>V: get_health_factor(user), get_position(user)
        LE->>O: get_price_or_fail(asset)
        LE-->>K: SaleQuote (repay, seized_value, bonus, assets, quote_timestamp)

        K->>LE: open_sale(caller, user, max_repay_amount, deadline)
        LE-->>K: SaleRecord (sale_id, status = Open)

        K->>LE: fill_sale(buyer, sale_id, max_repay_amount, min_seize_value, deadline)
        LE->>P: transfer borrow_asset & repay_for(engine, user, asset, repay)
        LE->>V: seize_collateral(engine, user, asset, seize_amount)
        LE-->>K: SaleFillResult (sale_id, user, repaid, seized, bonus)
    end

    rect rgb(245, 245, 245)
        note over K,V: Legacy Direct Path (Preserved ABI)
        K->>LE: liquidate(liquidator, user, max_repay_amount)
        LE->>P: transfer borrow_asset & repay_for(...)
        LE->>V: seize_collateral(...)
        LE-->>K: LiquidationResult (user, repaid, seized, bonus)
    end
```

---

## 2. Field Units, Precision & Protocol Constants

All numeric values in `LiquidationContract` use integer fixed-point arithmetic defined in `contracts/shared/src/constant.rs`:

| Constant / Field | Value / Type | Unit / Scaling | Notes |
|---|---|---|---|
| `PROTOCOL_QUOTE_PRECISION` | `10_000_000` (`i128`) | `10^7` (7 decimals) | `1.0` protocol quote unit (e.g., USDC). |
| `BPS_DENOMINATOR` | `10_000` (`i128`) | Basis points | `1 BPS = 0.01%`; `10_000 = 100%`. |
| `HEALTHY_HF_BPS` | `10_000` (`i128`) | BPS (`1.00`) | Positions with `hf_bps < 10_000` are liquidatable. |
| `TARGET_HF_BPS` | `11_000` (`i128`) | BPS (`1.10`) | Post-liquidation target health factor used by solver. |
| `LIQUIDATION_BONUS_BPS` | `800` (`u32`) | BPS (`8%`) | Bonus granted to liquidator/buyer on `repaid`. |
| `CLOSE_FACTOR_BPS` | `5_000` (`u32`) | BPS (`50%`) | Max fraction of `debt` repayable in a single partial liquidation. |
| `MIN_REMAINING_DEBT` | `10_000_000` (`i128`) | Quote units (`1.0`) | Dust threshold; remaining debt `< 1.0` triggers full debt repay. |
| `repaid`, `seized`, `bonus`, `max_repay_amount`, `min_seize_value` | `i128` | Quote units (`10^7`) | Scaled by `PROTOCOL_QUOTE_PRECISION`. |
| `CollateralAsset.amount`, `seize_amount` | `i128` | Base token units | Scaled by `10^asset_config.token_decimals`. |
| `PriceData.price` | `i128` | Oracle price units | Scaled by `10^asset_config.oracle_price_decimals`. |
| `deadline`, `quote_timestamp`, `oracle_timestamp`, `created_at`, `filled_at` | `u64` | Unix seconds | Compared against `env.ledger().timestamp()`. |
| `sale_id` | `u64` | Monotonic ID (`>= 1`) | Assigned sequentially; `0` is reserved / invalid. |

### Value-to-Token Conversion & Rounding

- **Quote value → token units (`value_to_token_amount`)**: uses **ceiling division** (`ceil_div`) so the engine never under-seizes collateral:
  $$\text{token\_amount} = \left\lceil \frac{\text{value} \times 10^{\text{token\_decimals} + \text{oracle\_price\_decimals}}}{\text{PROTOCOL\_QUOTE\_PRECISION} \times \text{price}} \right\rceil$$
- **Token units → quote value (`token_amount_to_value`)**: uses **floor division** so credited value never exceeds what was actually seized.
- **Liquidation bonus (`calculate_bonus`)**: uses **ceiling division**:
  $$\text{bonus} = \left\lceil \frac{\text{repaid} \times \text{LIQUIDATION\_BONUS\_BPS}}{\text{BPS\_DENOMINATOR}} \right\rceil$$

---

## 3. Existing ABI & Compatibility Guarantees

All existing entry points in `contracts/liquidation-engine/src/lib.rs` remain intact with identical signatures, return types, error codes, and semantics.

### Preserved ABI Mapping

| Entry Point | Parameters | Return Type | Auth | Preserved Behavior |
|---|---|---|---|---|
| `initialize` | `admin, vault, pool, oracle: Address` | `Result<(), EngineError>` | `admin.require_auth()` | One-time setup; enforces all four addresses are distinct; emits `Initialized`. |
| `set_admin` | `new_admin: Address` | `Result<(), EngineError>` | `current_admin.require_auth()` | Updates admin after distinctness check; emits `AdminChanged`. |
| `set_vault` | `vault: Address` | `Result<(), EngineError>` | `admin.require_auth()` | Updates vault address; emits `VaultUpdated`. |
| `set_pool` | `pool: Address` | `Result<(), EngineError>` | `admin.require_auth()` | Updates pool address; emits `PoolUpdated`. |
| `set_oracle` | `oracle: Address` | `Result<(), EngineError>` | `admin.require_auth()` | Updates oracle address; emits `OracleUpdated`. |
| `get_admin` | — | `Option<Address>` | None | Returns stored admin address or `None`. |
| `get_vault` | — | `Option<Address>` | None | Returns stored vault address or `None`. |
| `get_pool` | — | `Option<Address>` | None | Returns stored pool address or `None`. |
| `get_oracle` | — | `Option<Address>` | None | Returns stored oracle address or `None`. |
| `is_liquidatable` | `user: Address` | `bool` (panics on `EngineError`) | None | Returns `true` iff `debt > 0` and `hf_bps < 10_000`. |
| `calculate_bonus` | `repaid_amount: i128` | `i128` (panics on `EngineError`) | None | Returns `ceil(repaid_amount * 800 / 10_000)`; errors on `<= 0`. |
| `calculate_partial_repayment` | `user: Address` | `i128` (panics on `EngineError`) | None | Solves for `R` targeting `HF = 1.10`, capped by `50%` close factor with unsafe-HF and dust fallbacks. |
| `liquidate` | `liquidator, user: Address, max_repay_amount: i128` | `Result<LiquidationResult, EngineError>` | `liquidator.require_auth()` | Atomic repay + greedy largest-first collateral seize + 8% bonus; emits `Liquidated`. |

### Backward-Compatibility Guarantees for `liquidate`

1. **No Sale Record Required:** `liquidate(liquidator, user, max_repay_amount)` never requires a prior `quote_sale` or `open_sale` call. Callers pass `(liquidator, user, max_repay_amount)` and receive `LiquidationResult { user, repaid, seized, bonus }`.
2. **Active-Sale Supersession:** If an `Open` sale record exists for `user` when `liquidate` executes, `liquidate` atomically settles the position and marks the open sale `Cancelled` (or superseded) so legacy keepers are never blocked by un-filled quotes. Subsequent `fill_sale` calls against that `sale_id` fail cleanly with `EngineError::SaleAlreadyFilled` or `EngineError::NotLiquidatable`.
3. **Struct & Event Stability:** `LiquidationResult` (`{ user, repaid, seized, bonus }`) and `Liquidated` (`#[topic] user, #[topic] liquidator, repaid, seized, bonus`) retain their exact field order and types.
4. **Error Code Stability:** `EngineError` discriminants `1..=11` are frozen and never renumbered.

---

## 4. Sale Interface Specification

> **Status:** Interface specification for sale-aware integrators (`quote`, `open`, `fill`, `observe`). Core math, pause gates, and vault/pool settlement reuse the existing `liquidate.rs` primitives.

### 4.1 Identifiers & Data Types

```rust
#[contracttype]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaleStatus {
    Open = 0,
    Filled = 1,
    Expired = 2,
    Cancelled = 3,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SeizedAssetQuote {
    pub asset: Address,
    pub amount: i128,       // Base token units (10^token_decimals)
    pub value_quote: i128,  // Quote units (PROTOCOL_QUOTE_PRECISION)
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SaleQuote {
    pub user: Address,
    pub borrow_asset: Address,
    pub repay_amount: i128,             // Quote units (10^7)
    pub seized_value: i128,             // Quote units (10^7)
    pub bonus_amount: i128,             // Quote units (10^7)
    pub assets: Vec<SeizedAssetQuote>,  // Ordered by greedy largest-first selection
    pub quote_timestamp: u64,           // Ledger timestamp when quoted
    pub oracle_timestamp: u64,          // Oldest oracle PriceData.timestamp used
    pub deadline: u64,                  // Caller-supplied or defaulted expiry
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SaleRecord {
    pub sale_id: u64,                   // Monotonic ID (>= 1)
    pub status: SaleStatus,
    pub quote: SaleQuote,
    pub created_by: Address,
    pub created_at: u64,
    pub filled_by: Option<Address>,
    pub filled_at: Option<u64>,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct SaleFillResult {
    pub sale_id: u64,
    pub user: Address,
    pub buyer: Address,
    pub repaid: i128,                   // Quote units (10^7)
    pub seized: i128,                   // Quote units (10^7)
    pub bonus: i128,                    // Quote units (10^7)
}
```

### 4.2 Entry Points

| Entry Point | Signature | Mutates State | Auth & Preconditions |
|---|---|---|---|
| **Quote** | `quote_sale(env, user: Address, max_repay_amount: i128, deadline: u64) -> Result<SaleQuote, EngineError>` | No (read-only) | Permissionless. Requires `max_repay_amount > 0`, `deadline >= env.ledger().timestamp()`, `is_liquidatable(user) == true`, fresh oracle prices, and sufficient collateral. |
| **Open** | `open_sale(env, caller: Address, user: Address, max_repay_amount: i128, deadline: u64) -> Result<SaleRecord, EngineError>` | Yes | `caller.require_auth()`, `caller != user`. Rejects if an `Open`, non-expired sale already exists for `user` (`SaleAlreadyOpen`). If `deadline == 0`, defaults to `now + DEFAULT_SALE_TTL_SECS` (`300`s). |
| **Fill** | `fill_sale(env, buyer: Address, sale_id: u64, max_repay_amount: i128, min_seize_value: i128, deadline: u64) -> Result<SaleFillResult, EngineError>` | Yes | `buyer.require_auth()`, `buyer != user`. Checks pause flags, engine registration, `sale.status == Open`, `now <= deadline` and `now <= sale.quote.deadline`, oracle freshness, `repay <= max_repay_amount`, and `seized_value >= min_seize_value`. Transfers `borrow_asset`, calls `pool.repay_for`, calls `vault.seize_collateral`, transfers seized tokens to `buyer`, sets `status = Filled`. |
| **Observe by ID** | `get_sale(env, sale_id: u64) -> Option<SaleRecord>` | No (read-only) | Permissionless. Returns `None` if `sale_id == 0` or no record exists. |
| **Observe by User** | `get_user_sale(env, user: Address) -> Option<SaleRecord>` | No (read-only) | Permissionless. Returns the latest `SaleRecord` indexed for `user`, or `None` if the position has no sale record. |

### 4.3 Deadlines & Staleness Rules

1. **Transaction Deadline (`deadline: u64`):**
   - On `quote_sale` and `fill_sale`, `deadline` is mandatory (`deadline > 0`). If `env.ledger().timestamp() > deadline`, the call reverts with `EngineError::SaleExpired` (`#13`).
   - On `open_sale`, passing `deadline == 0` applies `DEFAULT_SALE_TTL_SECS = 300` (`env.ledger().timestamp() + 300`).
2. **Sale Record Expiry:**
   - A `SaleRecord` with `status == Open` is valid only while `env.ledger().timestamp() <= record.quote.deadline`.
   - Calling `fill_sale` after `record.quote.deadline` reverts with `EngineError::SaleExpired` (`#13`).
3. **Oracle Quote Staleness:**
   - When `fill_sale` executes, each asset's live `PriceData.timestamp` is checked against `env.ledger().timestamp().saturating_sub(max_quote_age_secs)` (default `300`s) and against the quoted `oracle_timestamp`. If the quote's price snapshot is older than `max_quote_age_secs` or price movement breaches `min_seize_value`, the call reverts with `EngineError::StaleQuote` (`#15`) or `EngineError::SlippageExceeded` (`#16`).

---

## 5. Typed Errors (`EngineError`)

`EngineError` is `#[repr(u32)]`. Codes `1..=11` are implemented in `contracts/liquidation-engine/src/errors.rs`; codes `12..=17` are reserved for the Sale Interface:

| Code | Variant | Status | Trigger Condition |
|---|---|---|---|
| `1` | `AlreadyInitialized` | Implemented | `initialize` called when `Admin` key already exists. |
| `2` | `NotInitialized` | Implemented | Required `Vault`, `Pool`, `Oracle`, or `Admin` storage key missing. |
| `3` | `Unauthorized` | Implemented | Missing/invalid auth, `caller == user` (self-liquidation), or engine mismatch on `vault.get_liquidation_engine()`. |
| `4` | `AlreadyAdmin` | Implemented | `set_admin` called with current admin address. |
| `5` | `InvalidAddress` | Implemented | Address collision among `admin`, `vault`, `pool`, `oracle`. |
| `6` | `InvalidAmount` | Implemented | Non-positive amount, insufficient collateral to cover `seized_value`, or token/pool/vault call failure. |
| `7` | `NotLiquidatable` | Implemented | `debt == 0` or `health_factor_bps >= 10_000`. |
| `8` | `NoPosition` | Implemented | User has no debt or no collateral position / asset config. |
| `9` | `Overflow` | Implemented | Checked arithmetic overflow or division by zero. |
| `10` | `VaultPaused` | Implemented | `vault.is_operation_paused(VaultPauseFlag::Liquidation)` is `true`. |
| `11` | `PoolPaused` | Implemented | `pool.is_operation_paused(PoolPauseFlag::Repay)` is `true`. |
| `12` | `SaleNotFound` | Sale Spec | `fill_sale` called for a `sale_id` with no stored `SaleRecord`. |
| `13` | `SaleExpired` | Sale Spec | `env.ledger().timestamp() > deadline` or `> record.quote.deadline`. |
| `14` | `SaleAlreadyFilled` | Sale Spec | `fill_sale` called on a `SaleRecord` whose `status` is `Filled` (or `Cancelled`). |
| `15` | `StaleQuote` | Sale Spec | Quote or underlying oracle `PriceData.timestamp` exceeds `max_quote_age_secs`. |
| `16` | `SlippageExceeded` | Sale Spec | Computed `repay > max_repay_amount` or `seized_value < min_seize_value`. |
| `17` | `SaleAlreadyOpen` | Sale Spec | `open_sale` called for a `user` who already has an `Open`, non-expired sale. |

---

## 6. Authorization & Security Invariants

1. **Caller Authentication:**
   - `liquidate`, `open_sale`, and `fill_sale` require `caller.require_auth()` / `buyer.require_auth()` before state mutation.
   - `quote_sale`, `get_sale`, `get_user_sale`, `is_liquidatable`, `calculate_bonus`, and `calculate_partial_repayment` are permissionless read/quote routes.
2. **Self-Liquidation Prevention:**
   - `liquidator == user` (on `liquidate`) and `buyer == user` / `caller == user` (on `fill_sale` / `open_sale`) are rejected with `EngineError::Unauthorized` (`#3`).
3. **Engine Registration Gate:**
   - Both `liquidate` and `fill_sale` verify `vault.get_liquidation_engine() == Some(env.current_contract_address())`, returning `EngineError::Unauthorized` (`#3`) if unregistered.
4. **Circuit Breakers:**
   - Both `liquidate` and `fill_sale` check `vault.is_operation_paused(VaultPauseFlag::Liquidation)` (`VaultPaused = 10`) and `pool.is_operation_paused(PoolPauseFlag::Repay)` (`PoolPaused = 11`) before moving funds.

---

## 7. Defaults for Existing Deployments & Positions Without Sale Records

When upgrading an existing `LiquidationContract` deployment or querying positions created prior to sale-record tracking:

| Item | Default / Fallback Behavior |
|---|---|
| **Sale nonce (`SaleNonce`)** | Absent in storage → treated as `0`; the first `open_sale` assigns `sale_id = 1`. |
| **Default sale TTL (`DefaultSaleTtlSecs`)** | Absent in storage → defaults to `300` seconds (5 minutes). |
| **Max quote age (`MaxQuoteAgeSecs`)** | Absent in storage → defaults to `300` seconds (5 minutes). |
| **`get_sale(sale_id)`** | Returns `None` for any `sale_id` without a stored `SaleRecord`. |
| **`get_user_sale(user)`** | Returns `None` for positions without a sale record (never panics or errors). |
| **`liquidate`, `is_liquidatable`, `calculate_bonus`, `calculate_partial_repayment`** | Operate directly against `VaultClient` and `PoolClient` with zero dependency on sale storage. |
| **Storage migration** | No backfill of historical `Liquidated` positions is required; historical liquidations remain observable via `Liquidated` events. |

---

## 8. Events

### Existing Events (`contracts/liquidation-engine/src/events.rs`)

- `Initialized { admin, vault, pool, oracle }`
- `Liquidated { #[topic] user, #[topic] liquidator, repaid, seized, bonus }`
- `AdminChanged { old_admin, new_admin }`
- `VaultUpdated { old_vault, new_vault }`
- `PoolUpdated { old_pool, new_pool }`
- `OracleUpdated { old_oracle, new_oracle }`

### Sale Interface Events

- `SaleOpened { #[topic] sale_id, #[topic] user, caller, repay_amount, deadline }`
- `SaleFilled { #[topic] sale_id, #[topic] user, #[topic] buyer, repaid, seized, bonus }`
- `SaleCancelled { #[topic] sale_id, #[topic] user, reason }`
