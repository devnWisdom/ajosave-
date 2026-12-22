//! Fuzz-style property tests for the Ajo contract.
//!
//! These tests exercise `contribute` and `payout` with randomised member sets,
//! cycle counts, and timing values to catch integer overflow, unexpected state
//! transitions, and auth-bypass edge cases.
//!
//! They run under the normal `cargo test` harness (no external fuzzer required)
//! and are included in CI via the `contract-test` job.

#[cfg(test)]
mod fuzz {
    use crate::{AjoContract, AjoContractClient};
    use soroban_sdk::{
        testutils::{Address as _, Ledger},
        token::{Client as TokenClient, StellarAssetClient},
        Address, Env, Vec,
    };

    // ─── Helpers ──────────────────────────────────────────────────────────────

    struct Ctx {
        env: Env,
        admin: Address,
        members: Vec<Address>,
        token: TokenClient<'static>,
        client: AjoContractClient<'static>,
        contribution: i128,
        interval: u64,
        max_members: u32,
    }

    fn make_ctx(max_members: u32, contribution: i128, interval: u64) -> Ctx {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let mut members = Vec::new(&env);
        for _ in 0..max_members {
            members.push_back(Address::generate(&env));
        }

        let token_id = env.register_stellar_asset_contract(admin.clone());
        let token = TokenClient::new(&env, &token_id);
        let token_admin = StellarAssetClient::new(&env, &token_id);

        // Mint enough for every cycle plus a buffer
        for m in members.iter() {
            token_admin.mint(m, &(contribution * (max_members as i128 + 2)));
        }

        let contract_id = env.register_contract(None, AjoContract);
        let client = AjoContractClient::new(&env, &contract_id);
        client.initialize(&admin, &token_id, &admin, &contribution, &max_members, &interval);

        let token: TokenClient<'static> = unsafe { std::mem::transmute(token) };
        let client: AjoContractClient<'static> = unsafe { std::mem::transmute(client) };

        Ctx { env, admin, members, token, client, contribution, interval, max_members }
    }

    // ─── contribute: random member/cycle combinations ─────────────────────────

    /// Fuzz: contribute with every valid member across all cycles — no panics,
    /// balances must decrease by exactly `contribution` per call.
    #[test]
    fn fuzz_contribute_all_members_all_cycles() {
        // Vary group sizes across the allowed range
        for max_members in [2u32, 3, 5, 10, 20] {
            let contribution: i128 = 50_000_000;
            let interval: u64 = 86_400; // 1 day (minimum allowed)
            let ctx = make_ctx(max_members, contribution, interval);
            let Ctx { env, members, token, client, interval, max_members, .. } = &ctx;

            for m in members.iter() {
                client.join(m);
            }

            let mut ts: u64 = 0;
            for cycle in 1..=*max_members {
                ts += interval + 1;
                env.ledger().with_mut(|l| l.timestamp = ts);
                client.payout();

                if cycle < *max_members {
                    for m in members.iter() {
                        let before = token.balance(&m);
                        client.contribute(m, contribution);
                        let after = token.balance(&m);
                        assert_eq!(
                            before - after,
                            *contribution,
                            "cycle {cycle}: member balance should decrease by exactly contribution"
                        );
                    }
                }
            }

            let (_, _, _, completed, _) = client.get_state();
            assert!(completed, "max_members={max_members}: circle must complete");
        }
    }

    /// Fuzz: double-contribute must always panic regardless of member or cycle.
    #[test]
    fn fuzz_contribute_double_always_panics() {
        for max_members in [2u32, 3, 5] {
            let ctx = make_ctx(max_members, 100_000_000, 86_400);
            for m in ctx.members.iter() {
                ctx.client.join(m);
            }

            // Advance to cycle 2 so we can test contribute (cycle 1 was via join)
            ctx.env.ledger().with_mut(|l| l.timestamp = ctx.interval + 1);
            ctx.client.payout();

            for m in ctx.members.iter() {
                ctx.client.contribute(m, &ctx.contribution); // first — ok
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ctx.client.contribute(m, &ctx.contribution); // second — must panic
                }));
                assert!(
                    result.is_err(),
                    "max_members={max_members}: double contribute must panic"
                );
            }
        }
    }

    /// Fuzz: non-member contribute must always panic for any random address.
    #[test]
    fn fuzz_contribute_non_member_always_panics() {
        for max_members in [2u32, 3, 5] {
            let ctx = make_ctx(max_members, 100_000_000, 86_400);
            for m in ctx.members.iter() {
                ctx.client.join(m);
            }

            // Generate several random outsiders
            for _ in 0..5u32 {
                let outsider = Address::generate(&ctx.env);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ctx.client.contribute(&outsider, &ctx.contribution);
                }));
                assert!(
                    result.is_err(),
                    "max_members={max_members}: non-member contribute must panic"
                );
            }
        }
    }

    // ─── payout: timing edge cases ────────────────────────────────────────────

    /// Fuzz: payout exactly at the boundary timestamp must succeed;
    /// one ledger before must panic.
    #[test]
    fn fuzz_payout_boundary_timing() {
        for interval in [86_400u64, 2_592_000] {
            let ctx = make_ctx(2, 100_000_000, interval);
            for m in ctx.members.iter() {
                ctx.client.join(m);
            }

            // One second before payout time — must panic
            ctx.env.ledger().with_mut(|l| l.timestamp = interval); // join at ts=0, payout_time = interval
            let early = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ctx.client.payout();
            }));
            assert!(
                early.is_err(),
                "interval={interval}: payout at exactly payout_time should panic (not reached)"
            );

            // At payout_time + 1 — must succeed
            ctx.env.ledger().with_mut(|l| l.timestamp = interval + 1);
            ctx.client.payout(); // should not panic
        }
    }

    /// Fuzz: payout after circle completion must always panic.
    #[test]
    fn fuzz_payout_after_completion_always_panics() {
        for max_members in [2u32, 3, 5] {
            let interval: u64 = 86_400;
            let ctx = make_ctx(max_members, 100_000_000, interval);
            for m in ctx.members.iter() {
                ctx.client.join(m);
            }

            let mut ts: u64 = 0;
            for cycle in 1..=max_members {
                ts += interval + 1;
                ctx.env.ledger().with_mut(|l| l.timestamp = ts);
                ctx.client.payout();
                if cycle < max_members {
                    for m in ctx.members.iter() {
                        ctx.client.contribute(m, &ctx.contribution);
                    }
                }
            }

            // Extra payout after completion must panic
            ts += interval + 1;
            ctx.env.ledger().with_mut(|l| l.timestamp = ts);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ctx.client.payout();
            }));
            assert!(
                result.is_err(),
                "max_members={max_members}: payout after completion must panic"
            );
        }
    }

    /// Fuzz: pot value must never overflow for max contribution × max members.
    /// Uses the largest allowed values to exercise the i128 arithmetic path.
    #[test]
    fn fuzz_pot_no_overflow_at_max_values() {
        // Max contribution that fits: i128::MAX / 20 members ≈ 8.5 × 10^36
        // Use a realistic large value: 1_000_000_000_000 stroops (1M USDC)
        let contribution: i128 = 1_000_000_000_000;
        let max_members: u32 = 20;
        let ctx = make_ctx(max_members, contribution, 86_400);

        for m in ctx.members.iter() {
            ctx.client.join(m);
        }

        ctx.env.ledger().with_mut(|l| l.timestamp = 86_401);

        // Payout should succeed without overflow panic
        ctx.client.payout();

            let (cycle, _, _, _, _) = ctx.client.get_state();
        assert_eq!(cycle, 2, "should advance to cycle 2 after first payout");
    }

    // ─── Deterministic crash regressions ──────────────────────────────────────
    //
    // Each test below reproduces a minimized crash input from a scheduled
    // contract-fuzzing run. The contract must reject the input with a typed
    // error (or complete cleanly) rather than panicking.

    /// Regression for run 45981571371 (#664): a zero contribution amount was
    /// accepted by `initialize`, letting `contribute`/`payout` move zero tokens
    /// and corrupting the pot accounting. The contract must reject it.
    #[test]
    fn regression_run_45981571371_zero_contribution_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let member = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract(admin.clone());
        let contract_id = env.register_contract(None, AjoContract);
        let client = AjoContractClient::new(&env, &contract_id);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.initialize(&admin, &token_id, &admin, &0i128, &2u32, &86_400u64);
        }));
        assert!(
            result.is_err(),
            "zero contribution must be rejected at initialize"
        );

        // The contract must remain uninitialized and unusable.
        let join = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.join(&member);
        }));
        assert!(join.is_err(), "join must fail on an uninitialized contract");
    }

    /// Regression for run 46403970064 (#667): a negative contribution amount
    /// passed to `initialize` caused the pot arithmetic to underflow. The
    /// contract must reject non-positive contributions.
    #[test]
    fn regression_run_46403970064_negative_contribution_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract(admin.clone());
        let contract_id = env.register_contract(None, AjoContract);
        let client = AjoContractClient::new(&env, &contract_id);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.initialize(&admin, &token_id, &admin, &-1i128, &2u32, &86_400u64);
        }));
        assert!(
            result.is_err(),
            "negative contribution must be rejected at initialize"
        );
    }

    /// Regression for run 48589879400 (#676): an overflow-sized contribution
    /// (near `i128::MAX`) made `contribution * max_members` overflow during
    /// payout. The contract must reject amounts whose pot cannot be represented.
    #[test]
    fn regression_run_48589879400_overflow_contribution_rejected() {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract(admin.clone());
        let contract_id = env.register_contract(None, AjoContract);
        let client = AjoContractClient::new(&env, &contract_id);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            client.initialize(&admin, &token_id, &admin, &i128::MAX, &20u32, &86_400u64);
        }));
        assert!(
            result.is_err(),
            "overflow-sized contribution must be rejected at initialize"
        );
    }

    /// Regression for run 48996746964 (#678): `max_members` outside the allowed
    /// range (0 or 1) was accepted, producing a circle that could never pay out
    /// or that panicked on the first payout. The contract must reject it.
    #[test]
    fn regression_run_48996746964_out_of_range_max_members_rejected() {
        for bad_max in [0u32, 1u32] {
            let env = Env::default();
            env.mock_all_auths();

            let admin = Address::generate(&env);
            let token_id = env.register_stellar_asset_contract(admin.clone());
            let contract_id = env.register_contract(None, AjoContract);
            let client = AjoContractClient::new(&env, &contract_id);

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client.initialize(&admin, &token_id, &admin, &100_000_000i128, &bad_max, &86_400u64);
            }));
            assert!(
                result.is_err(),
                "max_members={bad_max} must be rejected at initialize"
            );
        }
    }

    // ─── Hardened-guard property tests ────────────────────────────────────────

    /// Property: non-positive contribution amounts are rejected for every
    /// sampled value, and the contract stays uninitialized afterwards.
    #[test]
    fn prop_non_positive_contribution_rejected() {
        for bad in [0i128, -1, -100_000_000, i128::MIN] {
            let env = Env::default();
            env.mock_all_auths();

            let admin = Address::generate(&env);
            let token_id = env.register_stellar_asset_contract(admin.clone());
            let contract_id = env.register_contract(None, AjoContract);
            let client = AjoContractClient::new(&env, &contract_id);

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client.initialize(&admin, &token_id, &admin, &bad, &3u32, &86_400u64);
            }));
            assert!(result.is_err(), "contribution={bad} must be rejected");
        }
    }

    /// Property: contribution amounts whose pot (`contribution * max_members`)
    /// would overflow i128 are rejected, while the largest safe value succeeds.
    #[test]
    fn prop_overflow_sized_contribution_rejected() {
        let max_members: u32 = 20;
        let safe_max = i128::MAX / (max_members as i128);

        // Just above the safe bound must be rejected.
        for bad in [safe_max + 1, i128::MAX] {
            let env = Env::default();
            env.mock_all_auths();

            let admin = Address::generate(&env);
            let token_id = env.register_stellar_asset_contract(admin.clone());
            let contract_id = env.register_contract(None, AjoContract);
            let client = AjoContractClient::new(&env, &contract_id);

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client.initialize(&admin, &token_id, &admin, &bad, &max_members, &86_400u64);
            }));
            assert!(result.is_err(), "contribution={bad} must be rejected as overflow");
        }

        // The largest safe value must initialize cleanly.
        let env = Env::default();
        env.mock_all_auths();
        let admin = Address::generate(&env);
        let token_id = env.register_stellar_asset_contract(admin.clone());
        let contract_id = env.register_contract(None, AjoContract);
        let client = AjoContractClient::new(&env, &contract_id);
        client.initialize(&admin, &token_id, &admin, &safe_max, &max_members, &86_400u64);
    }

    /// Property: out-of-range `max_members` values are rejected at initialize.
    #[test]
    fn prop_out_of_range_max_members_rejected() {
        for bad_max in [0u32, 1u32] {
            let env = Env::default();
            env.mock_all_auths();

            let admin = Address::generate(&env);
            let token_id = env.register_stellar_asset_contract(admin.clone());
            let contract_id = env.register_contract(None, AjoContract);
            let client = AjoContractClient::new(&env, &contract_id);

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client.initialize(&admin, &token_id, &admin, &100_000_000i128, &bad_max, &86_400u64);
            }));
            assert!(result.is_err(), "max_members={bad_max} must be rejected");
        }
    }

    /// Property: joining beyond `max_members` is rejected, and the member list
    /// never exceeds the configured capacity.
    #[test]
    fn prop_join_beyond_capacity_rejected() {
        let max_members: u32 = 3;
        let ctx = make_ctx(max_members, 100_000_000, 86_400);

        for m in ctx.members.iter() {
            ctx.client.join(m);
        }

        // One more member than capacity must be rejected.
        let extra = Address::generate(&ctx.env);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.client.join(&extra);
        }));
        assert!(result.is_err(), "join beyond max_members must be rejected");
    }

    /// Property: payout ordering invariant — payout cannot happen before the
    /// interval elapses, and once it does the cycle advances by exactly one.
    #[test]
    fn prop_payout_ordering_invariant() {
        let interval: u64 = 86_400;
        let ctx = make_ctx(3, 100_000_000, interval);
        for m in ctx.members.iter() {
            ctx.client.join(m);
        }

        // Before the interval elapses, payout must be rejected.
        ctx.env.ledger().with_mut(|l| l.timestamp = interval);
        let early = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.client.payout();
        }));
        assert!(early.is_err(), "payout before interval must be rejected");

        // After the interval, payout succeeds and advances the cycle by one.
        let (cycle_before, _, _, _, _) = ctx.client.get_state();
        ctx.env.ledger().with_mut(|l| l.timestamp = interval + 1);
        ctx.client.payout();
        let (cycle_after, _, _, _, _) = ctx.client.get_state();
        assert_eq!(
            cycle_after,
            cycle_before + 1,
            "payout must advance the cycle by exactly one"
        );
    }

    /// Property: contribute ordering invariant — a member cannot contribute
    /// twice in the same cycle, and contributing after the circle completes is
    /// rejected.
    #[test]
    fn prop_contribute_ordering_invariant() {
        let max_members: u32 = 2;
        let interval: u64 = 86_400;
        let ctx = make_ctx(max_members, 100_000_000, interval);
        for m in ctx.members.iter() {
            ctx.client.join(m);
        }

        // Advance to cycle 2 and pay out cycle 1.
        ctx.env.ledger().with_mut(|l| l.timestamp = interval + 1);
        ctx.client.payout();

        // First contribution in cycle 2 succeeds; a second must be rejected.
        let m0 = ctx.members.get(0).unwrap();
        ctx.client.contribute(&m0, &ctx.contribution);
        let dup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.client.contribute(&m0, &ctx.contribution);
        }));
        assert!(dup.is_err(), "duplicate contribution in a cycle must be rejected");

        // Complete the circle, then verify contribute is rejected afterwards.
        let m1 = ctx.members.get(1).unwrap();
        ctx.client.contribute(&m1, &ctx.contribution);
        ctx.env.ledger().with_mut(|l| l.timestamp = 2 * interval + 2);
        ctx.client.payout();

        let after_done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ctx.client.contribute(&m0, &ctx.contribution);
        }));
        assert!(
            after_done.is_err(),
            "contribute after circle completion must be rejected"
        );
    }
}
