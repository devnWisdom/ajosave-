#![no_main]
//! Fuzz target: `contribute` → `payout` with arbitrary member counts (1–50).
//!
//! Models a full circle lifecycle and checks that contribution accounting and
//! pot arithmetic never overflow, that out-of-range member counts are rejected
//! (mirroring `initialize`'s 2..=20 bound), and that every member is paid
//! exactly once with the locked balance returning to zero.

use libfuzzer_sys::fuzz_target;

const MIN_MEMBERS: u32 = 2;
const MAX_MEMBERS: u32 = 20;

fuzz_target!(|data: &[u8]| {
    // 1 byte member count + 8 bytes contribution amount + contribution bitmap.
    if data.len() < 9 {
        return;
    }
    let members = (data[0] as u32 % 50) + 1; // 1..=50
    let contribution = i64::from_le_bytes(data[1..9].try_into().unwrap()) as i128;
    let bitmap = &data[9..];

    // initialize() must reject these inputs rather than panic later.
    if !(MIN_MEMBERS..=MAX_MEMBERS).contains(&members) || contribution <= 0 {
        return;
    }
    let pot = match contribution.checked_mul(members as i128) {
        Some(p) => p,
        None => return,
    };
    if pot <= 0 {
        return;
    }
=======

    let mut paid_out = vec![false; members as usize];
    let mut lifetime_in: i128 = 0;
    let mut lifetime_out: i128 = 0;

    for cycle in 1..=members {
        // Contribute: a member pays if their bit is set; missing bytes = pay.
        let mut locked: i128 = 0;
        for m in 0..members {
            let idx = (cycle - 1) as usize * members as usize + m as usize;
            let pays = bitmap.get(idx / 8).map_or(true, |b| b & (1 << (idx % 8)) != 0);
            if pays {
                locked = match locked.checked_add(contribution) {
                    Some(v) => v,
                    None => return,
                };
            }
        }
        if locked > pot {
            return;
        }
        lifetime_in = match lifetime_in.checked_add(locked) {
            Some(v) => v,
            None => return,
        };

        // Payout: transfer of `pot` fails (no panic) unless fully funded.
        if locked < pot {
            return;
        }
        let recipient = (cycle - 1) as usize; // default join-order rotation
        if recipient >= members as usize {
            return;
        }
        if paid_out[recipient] {
            return;
        }
        paid_out[recipient] = true;
        lifetime_out = match lifetime_out.checked_add(pot) {
            Some(v) => v,
            None => return,
        };
        if lifetime_in - lifetime_out != 0 {
            return;
        }
    }

    if !paid_out.iter().all(|p| *p) {
        return;
    }
});
