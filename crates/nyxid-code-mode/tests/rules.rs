use nyxid_code_mode::rules::*;

fn call(effect: Effect, state: State) -> Call {
    Call {
        effect,
        state,
        matched: true,
    }
}

fn apply(c: &mut Call, event: Event) {
    c.state = step(*c, event).expect("legal journal transition");
}

#[test]
fn mixed_group_drains_in_order_before_a_single_change() {
    let read = call(Effect::Read, State::Prepared);
    let change = call(Effect::Change, State::Prepared);
    let mut journal = [read, read, change, read];
    assert_eq!(
        next(&journal, 0, true, false),
        Action::Reads { first: 1, count: 2 }
    );
    for c in &mut journal[..2] {
        apply(c, Event::Schedule);
    }
    apply(&mut journal[1], Event::Settle(Disposition::Answer));
    assert_eq!(next(&journal, 0, true, false), Action::Stop);
    apply(&mut journal[0], Event::Recover);
    assert_eq!(next(&journal, 0, true, false), Action::Feed(1));
    assert_eq!(next(&journal, 1, true, false), Action::Feed(2));
    let Action::Mark(m) = next(&journal, 2, true, false) else {
        panic!()
    };
    assert_eq!(position(&m), 3);
    apply(&mut journal[2], Event::Marked);
    assert_eq!(send(marked(m, true).unwrap()), 3);
    apply(&mut journal[2], Event::Settle(Disposition::ToolError));
    assert_eq!(next(&journal, 2, true, false), Action::Feed(3));
    assert_eq!(
        next(&journal, 3, true, false),
        Action::Reads { first: 4, count: 1 }
    );
}

#[test]
fn all_arrival_orders_of_four_reads_feed_the_same_prefix() {
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                if a == b || a == c || b == c {
                    continue;
                }
                let mut journal = [call(Effect::Read, State::Reading); 4];
                for index in [a, b, c, 6 - a - b - c] {
                    assert_eq!(next(&journal, 0, true, false), Action::Stop);
                    apply(&mut journal[index], Event::Settle(Disposition::Answer));
                }
                for fed in 0..4 {
                    assert_eq!(next(&journal, fed, true, false), Action::Feed(fed + 1));
                }
            }
        }
    }
}

#[test]
fn request_and_read_boundaries() {
    let read = call(Effect::Read, State::Prepared);
    let mut journal = [read; 51];
    assert_eq!(next(&journal, 0, true, false), Action::Stop);
    assert_eq!(
        next(&journal[..50], 0, true, false),
        Action::Reads { first: 1, count: 8 }
    );
    journal[..49].fill(call(Effect::Read, State::Answered));
    assert_eq!(
        next(&journal[..50], 49, true, false),
        Action::Reads {
            first: 50,
            count: 1
        }
    );
    assert_eq!(
        next(&journal[..50], u32::MAX, true, false),
        Action::Mismatch
    );
    assert!(accept_answer(50, 50));
    for p in [0, 51, u32::MAX] {
        assert!(!accept_answer(p, p));
    }
    assert!(!accept_answer(2, 1));
}

#[test]
fn mismatch_anywhere_blocks_an_earlier_send() {
    for effect in [Effect::Read, Effect::Change] {
        let mut journal = [call(effect, State::Prepared); 50];
        assert_eq!(next(&journal, 0, false, false), Action::Mismatch);
        for comparison in [
            matches(50, 49, true, true),
            matches(50, 50, false, true),
            matches(50, 50, true, false),
        ] {
            journal[49].matched = comparison;
            assert_eq!(next(&journal, 0, true, false), Action::Mismatch);
        }
    }
}

#[test]
fn a_draining_group_does_not_hide_a_later_mismatch() {
    let mut journal = [
        call(Effect::Read, State::Reading),
        call(Effect::Change, State::Prepared),
    ];
    journal[1].matched = false;
    assert_eq!(next(&journal, 0, true, false), Action::Mismatch);
    journal[0] = call(Effect::Change, State::Dispatching);
    assert_eq!(next(&journal, 0, true, false), Action::Unknown(1));
}

#[test]
fn ambiguous_marker_or_loss_after_commit_never_reissues() {
    let mut journal = [call(Effect::Change, State::Prepared); 2];
    let Action::Mark(m) = next(&journal, 0, true, false) else {
        panic!()
    };
    assert_eq!(marked(m, false), None);
    apply(&mut journal[0], Event::Marked);
    assert_eq!(next(&journal, 0, true, false), Action::Unknown(1));
    assert_eq!(finish(&journal, false), Finish::Unknown(1));
    for event in [Event::Recover, Event::Settle(Disposition::Failed)] {
        let mut recovered = journal;
        apply(&mut recovered[0], event);
        for _ in 0..3 {
            apply(&mut recovered[0], Event::Recover);
            assert_eq!(next(&recovered, 0, true, false), Action::Unknown(1));
            assert_eq!(step(recovered[0], Event::Marked), None);
            assert_eq!(step(recovered[0], Event::Resume(Decision::Approved)), None);
        }
    }
    assert_eq!(settle(Effect::Read, Disposition::Failed), State::Answered);
}

#[test]
fn a_new_marker_requires_an_approved_unsent_wait() {
    let mut c = call(Effect::Change, State::Dispatching);
    apply(&mut c, Event::Settle(Disposition::Wait));
    apply(&mut c, Event::Recover);
    apply(&mut c, Event::Resume(Decision::Pending));
    assert_eq!(next(&[c], 0, true, false), Action::Await(1));
    assert_eq!(step(c, Event::Marked), None);
    let event = Event::Resume(resume(Decision::Approved, 9, 10));
    apply(&mut c, event);
    assert_eq!(step(c, event), None);
    let Action::Mark(m) = next(&[c], 0, true, false) else {
        panic!()
    };
    assert_eq!(send(marked(m, true).unwrap()), 1);
    apply(&mut c, Event::Marked);
    apply(&mut c, Event::Settle(Disposition::NotSent));
    assert_eq!(c.state, State::Refused);
    assert_eq!(step(c, Event::Marked), None);
    assert_eq!(next(&[c], 0, true, false), Action::Feed(1));
}

#[test]
fn background_owner_can_only_supply_a_receipt() {
    let mut c = call(Effect::Change, State::Dispatching);
    apply(&mut c, Event::Settle(Disposition::Background));
    assert_eq!(next(&[c], 0, true, false), Action::Await(1));
    assert_eq!(finish(&[c], false), Finish::Unknown(1));
    apply(&mut c, Event::Resume(Decision::Approved));
    apply(&mut c, Event::Recover);
    assert_eq!(next(&[c], 0, true, false), Action::Receipt(1));
    assert_eq!(finish(&[c], false), Finish::Unknown(1));
    assert_eq!(step(c, Event::Marked), None);
    assert_eq!(step(c, Event::Settle(Disposition::Wait)), None);
    apply(&mut c, Event::Settle(Disposition::Failed));
    assert_eq!(finish(&[c], false), Finish::Unknown(1));
}

#[test]
fn earliest_wait_and_expiry_at_equality_stop_later_work() {
    let wait = call(Effect::Read, State::Waiting);
    let mut journal = [wait, wait, call(Effect::Change, State::Prepared)];
    assert_eq!(next(&journal, 0, true, false), Action::Await(1));
    apply(&mut journal[0], Event::Resume(Decision::Approved));
    assert_eq!(
        next(&journal, 0, true, false),
        Action::Reads { first: 1, count: 1 }
    );
    apply(&mut journal[0], Event::Schedule);
    apply(&mut journal[0], Event::Settle(Disposition::Answer));
    assert_eq!(next(&journal, 0, true, false), Action::Feed(1));
    assert_eq!(next(&journal, 1, true, false), Action::Await(2));
    assert_eq!(resume(Decision::Approved, 10, 10), Decision::Expired);
    assert_eq!(resume(Decision::Pending, 11, 10), Decision::Expired);
    for d in [
        Decision::Denied,
        Decision::Expired,
        Decision::Revoked,
        Decision::Cancelled,
    ] {
        let mut stopped = journal;
        apply(&mut stopped[1], Event::Resume(resume(d, 8, 10)));
        apply(&mut stopped[1], Event::Recover);
        assert_eq!(next(&stopped, 0, true, false), Action::Stop);
    }
}

#[test]
fn buffered_waits_stay_inside_the_admitted_group() {
    let mut journal = [call(Effect::Read, State::Answered); 9];
    journal[0].state = State::Waiting;
    journal[7].state = State::Background;
    apply(&mut journal[0], Event::Resume(Decision::Approved));
    assert_eq!(
        next(&journal, 0, true, false),
        Action::Reads { first: 1, count: 1 }
    );
    journal[8].matched = false;
    assert_eq!(next(&journal, 0, true, false), Action::Mismatch);
    journal[8].matched = true;
    for index in [0, 3, 7] {
        let mut invalid = journal;
        invalid[index].effect = Effect::Change;
        assert_eq!(next(&invalid, 0, true, false), Action::Stop);
    }
    journal[8].state = State::Waiting;
    assert_eq!(next(&journal, 0, true, false), Action::Stop);
    journal[8].state = State::Prepared;
    journal[1].state = State::Prepared;
    assert_eq!(next(&journal, 0, true, false), Action::Stop);
}

#[test]
fn terminal_is_absorbing() {
    let journal = [call(Effect::Change, State::Prepared)];
    assert_eq!(finish(&journal, false), Finish::End);
    assert_eq!(finish(&journal, true), Finish::AlreadyEnded);
    assert_eq!(next(&journal, 0, true, true), Action::Stop);
}

#[test]
fn charges_are_exact_and_never_wrap() {
    for (debit, single, limit) in [
        (
            charge_answer as fn(u64, u64) -> Option<u64>,
            MAX_ANSWER,
            MAX_ANSWERS,
        ),
        (charge_fuel, MAX_REPLAY_FUEL, MAX_FUEL),
    ] {
        assert_eq!(debit(0, single + 1), None);
        let mut used = 0;
        for _ in 0..limit / single {
            used = debit(used, single).unwrap();
        }
        assert_eq!(used, limit);
        assert_eq!(debit(used, 1), None);
        assert_eq!(debit(u64::MAX, 1), None);
    }
    assert_eq!(charge(u64::MAX, 0, u64::MAX), Some(u64::MAX));
    assert_eq!(charge(u64::MAX, 1, u64::MAX), None);
}

#[test]
fn wire_and_value_limits_are_independent() {
    assert!(!fits(CLIENT_BYTES + 1, u64::MAX, 0, 0, false));
    for limit in [CHAT_BYTES, CLIENT_BYTES] {
        assert!(fits(limit, limit, 1, 1, false));
        assert!(!fits(limit + 1, limit, 1, 1, false));
        assert!(!fits(limit, limit, 0, 1, false));
        assert!(fits(limit, limit, 0, 1, true));
        assert!(!fits(0, limit, 1, 0, true));
        assert!(!fits(0, limit, MAX_VALUE + 1, MAX_VALUE + 1, false));
        assert!(fits(limit, limit, 100, MAX_VALUE + 1, true));
    }
}
