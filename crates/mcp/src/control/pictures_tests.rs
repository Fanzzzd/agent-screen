//! Which pictures a client has after its screenshots came and went.

use super::*;

const PLACE: i64 = 7;

fn place() -> Place {
    (String::new(), PLACE)
}

fn call(id: u64) -> RequestId {
    RequestId::Number(i64::try_from(id).unwrap())
}

impl Pictures {
    fn take(&mut self, id: u64, asked: Asked) {
        let entry = Entry {
            call: call(id),
            asked,
            done: 0,
            shot: Some(id),
        };
        self.answered((place(), entry));
        self.sent(&call(id));
    }

    /// What a call the host reads now is made with.
    fn now(&mut self) -> Vec<u64> {
        let asked = self.asked();
        let log = self.logs.get(&place());
        log.map_or(vec![], |log| log.seen(&call(0), asked))
    }
}

/// Every order of `0..n`.
fn orders(n: usize) -> Vec<Vec<usize>> {
    let Some(last) = n.checked_sub(1) else {
        return vec![vec![]];
    };
    let insert = |order: Vec<usize>| {
        (0..=order.len()).map(move |at| {
            let mut order = order.clone();
            order.insert(at, last);
            order
        })
    };
    orders(last).into_iter().flat_map(insert).collect()
}

/// Rounds of screenshots, each asked for once the round before was sent. A
/// client has those left of the last round that has any left.
#[test]
fn cancels_in_any_order_leave_the_last_round_that_has_a_picture_left() {
    for rounds in [
        &[1, 1, 1, 1][..],
        &[1, 2, 1],
        &[2, 1, 2],
        &[1, 3],
        &[1, 2, 2],
    ] {
        let count = rounds.iter().sum();
        for order in orders(count) {
            let mut pictures = Pictures::default();
            let mut left: Vec<Vec<u64>> = vec![];
            let mut next = 1..;
            for &size in rounds {
                let ids: Vec<u64> = next.by_ref().take(size).collect();
                let asked: Vec<_> = ids.iter().map(|_| pictures.asked()).collect();
                for (&id, asked) in ids.iter().zip(asked) {
                    pictures.take(id, asked);
                }
                left.push(ids);
            }
            for cancelled in order {
                let id = u64::try_from(cancelled).unwrap() + 1;
                for round in &mut left {
                    round.retain(|kept| *kept != id);
                }
                let expected = left.iter().rfind(|round| !round.is_empty());
                let expected = expected.cloned().unwrap_or_default();
                for _ in 0..2 {
                    pictures.cancelled(&call(id));
                    assert_eq!(pictures.now(), expected, "{rounds:?}");
                }
            }
        }
    }
}

#[test]
fn a_picture_pushed_out_is_unknown_until_a_new_one() {
    let mut pictures = Pictures::default();
    let last = u64::try_from(LOG_MAX).unwrap() + 2;
    for id in 1..=last {
        let asked = pictures.asked();
        pictures.take(id, asked);
    }
    assert_eq!(pictures.logs[&place()].entries.len(), LOG_MAX);
    assert_eq!(pictures.now(), [last]);
    for id in 3..=last {
        pictures.cancelled(&call(id));
    }
    assert_eq!(pictures.now(), [UNKNOWN]);
    let asked = pictures.asked();
    pictures.take(last + 1, asked);
    assert_eq!(pictures.now(), [last + 1]);
}

/// More at once than are kept: the client may have one that is not.
#[test]
fn too_many_pictures_at_once_leave_an_unknown_one() {
    let mut pictures = Pictures::default();
    let last = u64::try_from(LOG_MAX).unwrap() + 1;
    let asked = pictures.asked();
    for id in 1..=last {
        pictures.take(id, asked);
    }
    assert!(pictures.now().contains(&UNKNOWN));
}

#[test]
fn an_input_outdates_the_pictures_its_call_was_made_with() {
    let mut pictures = Pictures::default();
    let first = pictures.asked();
    pictures.take(1, first);
    let (waiting, input) = (pictures.asked(), pictures.asked());
    let beside = pictures.asked();
    pictures.take(2, beside);
    let went = Entry {
        call: call(9),
        asked: input,
        done: 0,
        shot: None,
    };
    pictures.log(place(), went);
    let seen = |pictures: &Pictures, id, asked| pictures.logs[&place()].seen(&call(id), asked);
    assert_eq!(pictures.now(), [2]);
    assert!(seen(&pictures, 9, input).is_empty());
    assert_eq!(seen(&pictures, 8, waiting), [1]);
    // A cancel takes back no input that went through, nor what it outdated.
    pictures.cancelled(&call(9));
    pictures.cancelled(&call(2));
    assert!(pictures.now().is_empty());
}
