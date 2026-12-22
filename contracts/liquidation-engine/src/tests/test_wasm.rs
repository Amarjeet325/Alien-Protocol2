#![cfg(test)]

//! Release-WASM liquidation route and Soroban resource-budget tests (issue #909).
//!
//! Requires the `wasm32v1-none` release artifacts to be built before compiling
//! tests (`include_bytes!` embeds them at compile time):
//!   cargo build --locked -p collateral-vault -p lending-pool -p liquidation-engine -p oracle-adapter --target wasm32v1-none --release

use soroban_sdk::testutils::{Address as _, EnvTestConfig, Ledger};
use soroban_sdk::{contract, contractimpl, contracttype, token, Address, Env, Vec};

use super::super::*;
use crate::errors::EngineError;
use crate::liquidate::{PoolPauseFlag, VaultPauseFlag};

const LIQUIDATION_ENGINE_WASM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32v1-none/release/liquidation_engine.wasm"
));
const ORACLE_ADAPTER_WASM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32v1-none/release/oracle_adapter.wasm"
));
const LENDING_POOL_WASM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32v1-none/release/lending_pool.wasm"
));
const COLLATERAL_VAULT_WASM: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../target/wasm32v1-none/release/collateral_vault.wasm"
));

#[soroban_sdk::contractclient(name = "OracleWasmClient")]
#[allow(dead_code)]
trait OracleWasm {
    fn initialize(env: Env, admin: Address, staleness_threshold: u64);
    fn set_price(env: Env, caller: Address, asset: Address, price: i128, timestamp: u64);
    fn get_price(env: Env, asset: Address) -> Option<shared::PriceData>;
    fn get_price_or_fail(env: Env, asset: Address) -> shared::PriceData;
}

// ---------------------------------------------------------------------------
// Deterministic Vault & Pool stand-ins for WASM liquidation execution.
//
// `collateral-vault`'s `seize_collateral` currently calls
// `pool.is_liquidatable`, which re-enters `vault.get_health_factor` and hits
// Soroban's contract re-entry guard. Using deterministic Vault/Pool stand-ins
// here lets us execute `liquidation_engine.wasm` and `oracle_adapter.wasm`
// end-to-end across arbitrary multi-asset baskets and liquidity depths without
// modifying unrelated contracts.
// ---------------------------------------------------------------------------

#[contracttype]
#[derive(Clone)]
enum WasmTestVaultKey {
    Engine,
    Position(Address),
    AssetConfig(Address),
    HealthFactor(Address),
    CollateralValue(Address),
    Paused(VaultPauseFlag),
}

#[contract]
struct DeterministicVault;

#[contractimpl]
impl DeterministicVault {
    pub fn set_liquidation_engine(env: Env, engine: Address) {
        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::Engine, &engine);
    }

    pub fn set_position(env: Env, position: shared::Position) {
        env.storage().persistent().set(
            &WasmTestVaultKey::Position(position.user.clone()),
            &position,
        );
    }

    pub fn set_asset_config(env: Env, asset: Address, config: shared::AssetConfig) {
        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::AssetConfig(asset), &config);
    }

    pub fn set_health_factor(env: Env, user: Address, hf: i128) {
        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::HealthFactor(user), &hf);
    }

    pub fn set_collateral_value(env: Env, user: Address, value: i128) {
        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::CollateralValue(user), &value);
    }

    pub fn set_operation_paused(env: Env, operation: VaultPauseFlag, paused: bool) {
        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::Paused(operation), &paused);
    }

    pub fn is_operation_paused(env: Env, operation: VaultPauseFlag) -> bool {
        env.storage()
            .persistent()
            .get(&WasmTestVaultKey::Paused(operation))
            .unwrap_or(false)
    }

    pub fn get_liquidation_engine(env: Env) -> Option<Address> {
        env.storage().persistent().get(&WasmTestVaultKey::Engine)
    }

    pub fn get_position(env: Env, user: Address) -> shared::Position {
        env.storage()
            .persistent()
            .get(&WasmTestVaultKey::Position(user))
            .expect("no position")
    }

    pub fn get_asset_config(env: Env, asset: Address) -> shared::AssetConfig {
        env.storage()
            .persistent()
            .get(&WasmTestVaultKey::AssetConfig(asset))
            .expect("no asset config")
    }

    pub fn get_health_factor(env: Env, user: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&WasmTestVaultKey::HealthFactor(user))
            .unwrap_or(i128::MAX)
    }

    pub fn get_collateral_value(env: Env, user: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&WasmTestVaultKey::CollateralValue(user))
            .unwrap_or(0)
    }

    pub fn seize_collateral(
        env: Env,
        liquidation_engine: Address,
        user: Address,
        asset: Address,
        amount: i128,
    ) {
        let engine: Address = env
            .storage()
            .persistent()
            .get(&WasmTestVaultKey::Engine)
            .expect("engine not set");
        assert_eq!(liquidation_engine, engine);
        liquidation_engine.require_auth();

        let mut position: shared::Position = env
            .storage()
            .persistent()
            .get(&WasmTestVaultKey::Position(user.clone()))
            .expect("no position");

        let mut found = false;
        let len = position.collateral.len();
        for i in 0..len {
            let mut item = position.collateral.get_unchecked(i);
            if item.asset == asset {
                assert!(item.amount >= amount, "insufficient collateral");
                item.amount -= amount;
                position.collateral.set(i, item);
                found = true;
                break;
            }
        }
        assert!(found, "asset not in position");

        env.storage()
            .persistent()
            .set(&WasmTestVaultKey::Position(user), &position);
        token::Client::new(&env, &asset).transfer(
            &env.current_contract_address(),
            &liquidation_engine,
            &amount,
        );
    }
}

#[contracttype]
#[derive(Clone)]
enum WasmTestPoolKey {
    BorrowAsset,
    Debt(Address),
    Paused(PoolPauseFlag),
}

#[contract]
struct DeterministicPool;

#[contractimpl]
impl DeterministicPool {
    pub fn set_borrow_asset(env: Env, asset: Address) {
        env.storage()
            .persistent()
            .set(&WasmTestPoolKey::BorrowAsset, &asset);
    }

    pub fn set_user_debt(env: Env, user: Address, debt: i128) {
        env.storage()
            .persistent()
            .set(&WasmTestPoolKey::Debt(user), &debt);
    }

    pub fn set_operation_paused(env: Env, operation: PoolPauseFlag, paused: bool) {
        env.storage()
            .persistent()
            .set(&WasmTestPoolKey::Paused(operation), &paused);
    }

    pub fn is_operation_paused(env: Env, operation: PoolPauseFlag) -> bool {
        env.storage()
            .persistent()
            .get(&WasmTestPoolKey::Paused(operation))
            .unwrap_or(false)
    }

    pub fn get_borrow_asset(env: Env) -> Option<Address> {
        env.storage()
            .persistent()
            .get(&WasmTestPoolKey::BorrowAsset)
    }

    pub fn get_user_debt(env: Env, user: Address) -> i128 {
        env.storage()
            .persistent()
            .get(&WasmTestPoolKey::Debt(user))
            .unwrap_or(0)
    }

    pub fn repay_for(env: Env, payer: Address, user: Address, asset: Address, amount: i128) {
        payer.require_auth();
        let borrow_asset = Self::get_borrow_asset(env.clone()).expect("no borrow asset");
        assert_eq!(asset, borrow_asset);

        let debt = Self::get_user_debt(env.clone(), user.clone());
        assert!(amount > 0 && amount <= debt, "invalid repay amount");

        token::Client::new(&env, &asset).transfer(&payer, env.current_contract_address(), &amount);
        env.storage()
            .persistent()
            .set(&WasmTestPoolKey::Debt(user), &(debt - amount));
    }
}

struct WasmSetup {
    env: Env,
    admin: Address,
    oracle: OracleWasmClient<'static>,
    vault_id: Address,
    vault: DeterministicVaultClient<'static>,
    pool_id: Address,
    pool: DeterministicPoolClient<'static>,
    engine_id: Address,
    engine: LiquidationContractClient<'static>,
    borrow_admin: token::StellarAssetClient<'static>,
    borrow_client: token::Client<'static>,
    user: Address,
    liquidator: Address,
}

fn new_test_env() -> Env {
    let env = Env::new_with_config(EnvTestConfig {
        capture_snapshot_at_drop: false,
    });
    env.mock_all_auths_allowing_non_root_auth();
    env.ledger().set_timestamp(1_000);
    env
}

fn setup_wasm_env() -> WasmSetup {
    let env = new_test_env();

    let admin = Address::generate(&env);
    let user = Address::generate(&env);
    let liquidator = Address::generate(&env);

    let oracle_id = env.register(ORACLE_ADAPTER_WASM, ());
    let oracle = OracleWasmClient::new(&env, &oracle_id);
    oracle.initialize(&admin, &3_600);

    let vault_id = env.register(DeterministicVault, ());
    let vault = DeterministicVaultClient::new(&env, &vault_id);

    let pool_id = env.register(DeterministicPool, ());
    let pool = DeterministicPoolClient::new(&env, &pool_id);

    let engine_id = env.register(LIQUIDATION_ENGINE_WASM, ());
    let engine = LiquidationContractClient::new(&env, &engine_id);

    let borrow_contract = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let borrow_token = borrow_contract.address();
    let borrow_admin = token::StellarAssetClient::new(&env, &borrow_token);
    let borrow_client = token::Client::new(&env, &borrow_token);

    vault.set_liquidation_engine(&engine_id);
    pool.set_borrow_asset(&borrow_token);
    engine.initialize(&admin, &vault_id, &pool_id, &oracle_id);

    WasmSetup {
        env,
        admin,
        oracle,
        vault_id,
        vault,
        pool_id,
        pool,
        engine_id,
        engine,
        borrow_admin,
        borrow_client,
        user,
        liquidator,
    }
}

fn measure_default_budget<F, R>(env: &Env, f: F) -> (R, u64, u64)
where
    F: FnOnce() -> R,
{
    let mut budget = env.cost_estimate().budget();
    budget.reset_default();
    let result = f();
    let cpu = budget.cpu_instruction_cost();
    let mem = budget.memory_bytes_cost();
    (result, cpu, mem)
}

fn default_asset_config() -> shared::AssetConfig {
    shared::AssetConfig {
        token_decimals: 7,
        oracle_price_decimals: 7,
        max_ltv_bps: 7_000,
        liquidation_threshold_bps: 8_000,
    }
}

/// Exercises all read, admin, and quote-math routes on `liquidation_engine.wasm`
/// wired to all four compiled release WASM contracts (`liquidation_engine.wasm`,
/// `collateral_vault.wasm`, `lending_pool.wasm`, `oracle_adapter.wasm`) without
/// any external quote service.
#[test]
fn test_wasm_all_routes_against_four_release_wasms() {
    let env = new_test_env();

    let admin = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let user = Address::generate(&env);
    let lp = Address::generate(&env);

    let oracle_id = env.register(ORACLE_ADAPTER_WASM, ());
    let oracle = OracleWasmClient::new(&env, &oracle_id);
    oracle.initialize(&admin, &3_600);

    let vault_id = env.register(COLLATERAL_VAULT_WASM, ());
    let vault = collateral_vault::VaultContractClient::new(&env, &vault_id);

    let pool_id = env.register(LENDING_POOL_WASM, ());
    let pool = lending_pool::PoolContractClient::new(&env, &pool_id);

    let engine_id = env.register(LIQUIDATION_ENGINE_WASM, ());
    let engine = LiquidationContractClient::new(&env, &engine_id);

    let collateral_token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let collateral_admin = token::StellarAssetClient::new(&env, &collateral_token);

    let borrow_token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let borrow_admin = token::StellarAssetClient::new(&env, &borrow_token);

    vault.initialize(&admin, &pool_id, &oracle_id, &engine_id);
    pool.initialize(&admin, &vault_id, &oracle_id, &borrow_token, &800u32);

    let (_, init_cpu, init_mem) = measure_default_budget(&env, || {
        engine.initialize(&admin, &vault_id, &pool_id, &oracle_id);
    });
    assert!(init_cpu < 100_000_000);
    assert!(init_mem < 40 * 1024 * 1024);

    assert_eq!(engine.get_admin(), Some(admin.clone()));
    assert_eq!(engine.get_vault(), Some(vault_id.clone()));
    assert_eq!(engine.get_pool(), Some(pool_id.clone()));
    assert_eq!(engine.get_oracle(), Some(oracle_id.clone()));

    // Deterministic liquidity and on-chain oracle pricing.
    vault.add_supported_asset(&collateral_token);
    oracle.set_price(&admin, &collateral_token, &10_000_000, &1_000);

    borrow_admin.mint(&lp, &5_000_000_000);
    pool.supply(&lp, &5_000_000_000);

    collateral_admin.mint(&user, &1_000_000_000);
    vault.deposit(&user, &collateral_token, &1_000_000_000);
    pool.borrow(&user, &borrow_token, &500_000_000);

    // Healthy state check via WASM cross-contract calls.
    assert!(!engine.is_liquidatable(&user));

    // Crash price to $0.60 -> HF = 9_600 bps (< 10_000 bps).
    env.ledger().set_timestamp(1_001);
    oracle.set_price(&admin, &collateral_token, &6_000_000, &1_001);

    let (liquidatable, liq_check_cpu, liq_check_mem) =
        measure_default_budget(&env, || engine.is_liquidatable(&user));
    assert!(liquidatable);
    assert!(liq_check_cpu < 100_000_000);
    assert!(liq_check_mem < 40 * 1024 * 1024);

    let (partial_repay, partial_cpu, partial_mem) =
        measure_default_budget(&env, || engine.calculate_partial_repayment(&user));
    assert_eq!(partial_repay, 250_000_000);
    assert!(partial_cpu < 100_000_000);
    assert!(partial_mem < 40 * 1024 * 1024);

    let (bonus, bonus_cpu, bonus_mem) =
        measure_default_budget(&env, || engine.calculate_bonus(&partial_repay));
    assert_eq!(bonus, 20_000_000);
    assert!(bonus_cpu < 100_000_000);
    assert!(bonus_mem < 40 * 1024 * 1024);

    // Admin setter routes against release WASM.
    let alt_oracle = Address::generate(&env);
    let alt_pool = Address::generate(&env);
    let alt_vault = Address::generate(&env);

    engine.set_oracle(&alt_oracle);
    assert_eq!(engine.get_oracle(), Some(alt_oracle));
    engine.set_pool(&alt_pool);
    assert_eq!(engine.get_pool(), Some(alt_pool));
    engine.set_vault(&alt_vault);
    assert_eq!(engine.get_vault(), Some(alt_vault));
    engine.set_admin(&new_admin);
    assert_eq!(engine.get_admin(), Some(new_admin));
}

/// Exercises both partial-liquidation and full-close routes on `liquidation_engine.wasm`
/// with `oracle_adapter.wasm` and deterministic liquidity.
#[test]
fn test_wasm_liquidate_partial_and_full_routes_with_deterministic_liquidity() {
    let s = setup_wasm_env();

    let collateral_token = s
        .env
        .register_stellar_asset_contract_v2(Address::generate(&s.env))
        .address();
    let collateral_admin = token::StellarAssetClient::new(&s.env, &collateral_token);
    let collateral_client = token::Client::new(&s.env, &collateral_token);

    collateral_admin.mint(&s.vault_id, &1_000_000_000);
    s.borrow_admin.mint(&s.liquidator, &2_000_000_000);

    s.vault
        .set_asset_config(&collateral_token, &default_asset_config());
    let mut collateral = Vec::new(&s.env);
    collateral.push_back(shared::CollateralAsset {
        asset: collateral_token.clone(),
        amount: 1_000_000_000,
    });
    s.vault.set_position(&shared::Position {
        user: s.user.clone(),
        collateral,
    });

    // Partial liquidation path: $600 collateral, $500 debt, HF = 9_600 -> repay $250 + 8% bonus ($20) = $270.
    s.oracle
        .set_price(&s.admin, &collateral_token, &6_000_000, &1_000);
    s.vault.set_collateral_value(&s.user, &600_000_000);
    s.vault.set_health_factor(&s.user, &9_600);
    s.pool.set_user_debt(&s.user, &500_000_000);

    let (partial_res, partial_cpu, partial_mem) = measure_default_budget(&s.env, || {
        s.engine.liquidate(&s.liquidator, &s.user, &i128::MAX)
    });
    assert_eq!(partial_res.repaid, 250_000_000);
    assert_eq!(partial_res.bonus, 20_000_000);
    assert_eq!(partial_res.seized, 270_000_000);
    assert_eq!(s.pool.get_user_debt(&s.user), 250_000_000);
    assert_eq!(collateral_client.balance(&s.liquidator), 450_000_000);
    assert_eq!(s.borrow_client.balance(&s.pool_id), 250_000_000);
    assert!(partial_cpu < 100_000_000);
    assert!(partial_mem < 40 * 1024 * 1024);

    // Full close path: remaining collateral $330, debt $250 -> crash to $0.40 ($220 collateral, HF = 7_040).
    // Close factor 50% ($125) would leave HF < 1.0, so solver triggers full close of $250.
    s.env.ledger().set_timestamp(1_001);
    s.oracle
        .set_price(&s.admin, &collateral_token, &4_000_000, &1_001);
    s.vault.set_collateral_value(&s.user, &220_000_000);
    s.vault.set_health_factor(&s.user, &7_040);

    // Top up vault with enough collateral to cover 250 * 1.08 / 0.40 = 675 tokens (550 remain).
    collateral_admin.mint(&s.vault_id, &200_000_000);
    let mut pos2 = s.vault.get_position(&s.user);
    let mut first = pos2.collateral.get_unchecked(0);
    first.amount += 200_000_000;
    pos2.collateral.set(0, first);
    s.vault.set_position(&pos2);
    s.vault.set_collateral_value(&s.user, &300_000_000);
    s.vault.set_health_factor(&s.user, &9_600);

    // With $300 collateral and $250 debt, 50% repay ($125 + $10 = $135) leaves $165 * 0.8 / $125 = 10_560,
    // so pass a smaller collateral value ($260, HF = 8_320) where 50% leaves $125 * 0.8 / $125 = 8_000 < 10_000 -> full close!
    s.vault.set_collateral_value(&s.user, &260_000_000);
    s.vault.set_health_factor(&s.user, &8_320);

    let (full_res, full_cpu, full_mem) = measure_default_budget(&s.env, || {
        s.engine.liquidate(&s.liquidator, &s.user, &i128::MAX)
    });
    assert_eq!(full_res.repaid, 250_000_000);
    assert_eq!(full_res.bonus, 20_000_000);
    assert_eq!(full_res.seized, 270_000_000);
    assert_eq!(s.pool.get_user_debt(&s.user), 0);
    assert!(full_cpu < 100_000_000);
    assert!(full_mem < 40 * 1024 * 1024);
}

fn run_multi_asset_basket_liquidation(
    basket_len: u32,
) -> (Result<LiquidationResult, EngineError>, u64, u64) {
    let s = setup_wasm_env();
    s.borrow_admin.mint(&s.liquidator, &10_000_000_000);

    let mut collateral = Vec::new(&s.env);
    let per_asset_amount: i128 = 100_000_000; // 10 tokens @ $1.00 = $10 each
    let total_value = per_asset_amount * (basket_len as i128);

    for i in 0..basket_len {
        let token_addr = s
            .env
            .register_stellar_asset_contract_v2(Address::generate(&s.env))
            .address();
        let token_admin = token::StellarAssetClient::new(&s.env, &token_addr);
        token_admin.mint(&s.vault_id, &per_asset_amount);
        s.vault
            .set_asset_config(&token_addr, &default_asset_config());
        s.oracle
            .set_price(&s.admin, &token_addr, &10_000_000, &1_000);
        // Slightly descending amounts so greedy largest-first visits every asset deterministically.
        collateral.push_back(shared::CollateralAsset {
            asset: token_addr,
            amount: per_asset_amount - (i as i128),
        });
    }

    s.vault.set_position(&shared::Position {
        user: s.user.clone(),
        collateral,
    });
    s.vault.set_collateral_value(&s.user, &total_value);
    // Debt = 85% of collateral value -> HF = 9_411 bps (< 10_000 bps).
    // Full close path seizes across all assets in the basket.
    let debt = (total_value * 85) / 100;
    s.vault.set_health_factor(&s.user, &9_411);
    s.pool.set_user_debt(&s.user, &debt);

    let mut budget = s.env.cost_estimate().budget();
    budget.reset_default();
    let res = s
        .engine
        .try_liquidate(&s.liquidator, &s.user, &i128::MAX)
        .map(|r| r.unwrap())
        .map_err(|e| e.unwrap());
    let cpu = budget.cpu_instruction_cost();
    let mem = budget.memory_bytes_cost();
    (res, cpu, mem)
}

/// Measures Soroban CPU and memory budgets across increasing collateral basket
/// sizes against `liquidation_engine.wasm`, verifying the largest supported
/// multi-asset basket within default Soroban limits (100M CPU instructions,
/// 40 MiB memory).
#[test]
fn test_wasm_largest_supported_basket_and_budget_limits() {
    let mut last_ok: Option<(u32, u64, u64)> = None;

    for basket_len in [1u32, 3, 5, 10, 15, 20, 25, 30] {
        let (res, cpu, mem) = run_multi_asset_basket_liquidation(basket_len);
        assert!(
            res.is_ok(),
            "unexpected contract error {:?} at basket_len={}",
            res,
            basket_len
        );
        assert!(
            cpu <= 100_000_000,
            "cpu {} exceeded 100M for len {}",
            cpu,
            basket_len
        );
        assert!(
            mem <= 40 * 1024 * 1024,
            "mem {} exceeded 40MiB for len {}",
            mem,
            basket_len
        );
        last_ok = Some((basket_len, cpu, mem));
    }

    let (max_len, max_cpu, max_mem) = last_ok.expect("at least basket_len=1 must succeed");
    assert!(
        max_len >= 12,
        "expected at least 12-asset basket to fit in default Soroban budget, got {} (cpu={}, mem={})",
        max_len,
        max_cpu,
        max_mem
    );
}

/// Verifies that an oversized collateral basket exceeding Soroban's default
/// resource budget is predictably rejected by the host (`Budget(ExceededLimit)`).
#[test]
#[should_panic(expected = "ExceededLimit")]
fn test_wasm_oversized_basket_rejected_by_soroban_budget() {
    let _ = run_multi_asset_basket_liquidation(60);
}

/// Verifies that out-of-bounds lots, amounts, and authorization/pause paths
/// are rejected predictably with typed `EngineError` codes on `liquidation_engine.wasm`.
#[test]
fn test_wasm_out_of_bounds_lots_and_paths_rejected_predictably() {
    let s = setup_wasm_env();

    let collateral_token = s
        .env
        .register_stellar_asset_contract_v2(Address::generate(&s.env))
        .address();
    let collateral_admin = token::StellarAssetClient::new(&s.env, &collateral_token);

    collateral_admin.mint(&s.vault_id, &1_000_000_000);
    s.borrow_admin.mint(&s.liquidator, &2_000_000_000);

    s.vault
        .set_asset_config(&collateral_token, &default_asset_config());
    let mut collateral = Vec::new(&s.env);
    collateral.push_back(shared::CollateralAsset {
        asset: collateral_token.clone(),
        amount: 1_000_000_000,
    });
    s.vault.set_position(&shared::Position {
        user: s.user.clone(),
        collateral,
    });
    s.oracle
        .set_price(&s.admin, &collateral_token, &6_000_000, &1_000);
    s.vault.set_collateral_value(&s.user, &600_000_000);
    s.vault.set_health_factor(&s.user, &9_600);
    s.pool.set_user_debt(&s.user, &500_000_000);

    // 1. Non-positive max_repay_amount (0 and negative) -> InvalidAmount (#6).
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &0),
        Err(Ok(EngineError::InvalidAmount))
    );
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &-100),
        Err(Ok(EngineError::InvalidAmount))
    );

    // 2. Self-liquidation -> Unauthorized (#3).
    assert_eq!(
        s.engine.try_liquidate(&s.user, &s.user, &100_000_000),
        Err(Ok(EngineError::Unauthorized))
    );

    // 3. Paused vault / paused pool -> VaultPaused (#10) / PoolPaused (#11).
    s.vault
        .set_operation_paused(&VaultPauseFlag::Liquidation, &true);
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &100_000_000),
        Err(Ok(EngineError::VaultPaused))
    );
    s.vault
        .set_operation_paused(&VaultPauseFlag::Liquidation, &false);

    s.pool.set_operation_paused(&PoolPauseFlag::Repay, &true);
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &100_000_000),
        Err(Ok(EngineError::PoolPaused))
    );
    s.pool.set_operation_paused(&PoolPauseFlag::Repay, &false);

    // 4. Unregistered engine on vault -> Unauthorized (#3).
    s.vault.set_liquidation_engine(&Address::generate(&s.env));
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &100_000_000),
        Err(Ok(EngineError::Unauthorized))
    );
    s.vault.set_liquidation_engine(&s.engine_id);

    // 5. Healthy position -> NotLiquidatable (#7).
    s.vault.set_health_factor(&s.user, &12_000);
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &100_000_000),
        Err(Ok(EngineError::NotLiquidatable))
    );
    s.vault.set_health_factor(&s.user, &9_600);

    // 6. Out-of-bounds lot: collateral balance cannot cover seized_value -> InvalidAmount (#6),
    //    with all state rolled back atomically.
    s.env.ledger().set_timestamp(1_001);
    s.oracle
        .set_price(&s.admin, &collateral_token, &1_000_000, &1_001); // $0.10 -> $100 total collateral
    s.vault.set_collateral_value(&s.user, &100_000_000);
    s.vault.set_health_factor(&s.user, &1_600);

    let debt_before = s.pool.get_user_debt(&s.user);
    let liq_bal_before = s.borrow_client.balance(&s.liquidator);
    assert_eq!(
        s.engine.try_liquidate(&s.liquidator, &s.user, &i128::MAX),
        Err(Ok(EngineError::InvalidAmount))
    );
    assert_eq!(s.pool.get_user_debt(&s.user), debt_before);
    assert_eq!(s.borrow_client.balance(&s.liquidator), liq_bal_before);
}
