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
        self.take_part(id, asked, false);
    }

    fn take_part(&mut self, id: u64, asked: Asked, zoom: bool) {
        let entry = Entry {
            call: call(id),
            asked,
            done: 0,
            shot: Some(id),
            zoom,
        };
        self.answered((place(), entry));
        self.sent(&call(id));
    }

    /// An input of call `id` went through.
    fn act(&mut self, id: u64, asked: Asked) {
        let entry = Entry {
            call: call(id),
            asked,
            done: 0,
            shot: None,
            zoom: false,
        };
        self.log(place(), entry);
    }

    fn seen(&self, id: u64, asked: Asked) -> Vec<u64> {
        let log = self.logs.get(&place());
        log.map_or(vec![], |log| log.seen(&call(id), asked))
    }

    /// What a call the host reads now is made with.
    fn now(&mut self) -> Vec<u64> {
        let asked = self.asked();
        self.seen(0, asked)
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

/// Whole pictures and zooms (`z`), one after another: the client has what is
/// left from the last whole one on.
#[test]
fn a_zoom_adds_to_the_whole_picture_before_it() {
    for kinds in ["wzzw", "zwzz", "wzwz", "zzwz", "wwzz", "wzzz"] {
        for order in orders(kinds.len()) {
            let mut pictures = Pictures::default();
            let mut left: Vec<(u64, char)> = (1..).zip(kinds.chars()).collect();
            for &(id, kind) in &left {
                let asked = pictures.asked();
                pictures.take_part(id, asked, kind == 'z');
            }
            for cancelled in order {
                let id = u64::try_from(cancelled).unwrap() + 1;
                pictures.cancelled(&call(id));
                left.retain(|(kept, _)| *kept != id);
                let whole = left.iter().rposition(|(_, kind)| *kind == 'w');
                let since = left.iter().skip(whole.unwrap_or(0));
                let expected: Vec<u64> = since.map(|(id, _)| *id).collect();
                assert_eq!(pictures.now(), expected, "{kinds}");
            }
        }
    }
}

/// So many zooms that the whole picture before them is no longer known.
#[test]
fn zooms_that_push_out_the_whole_picture_leave_it_unknown() {
    let mut pictures = Pictures::default();
    let first = pictures.asked();
    pictures.take(1, first);
    let most = u64::try_from(LOG_MAX).unwrap();
    for id in 2..=most + 5 {
        let asked = pictures.asked();
        pictures.take_part(id, asked, true);
        let now = pictures.now();
        assert!(now.contains(if id > most { &UNKNOWN } else { &1 }));
        assert!(now.len() <= LOG_MAX + 1);
    }
    let asked = pictures.asked();
    pictures.take(99, asked);
    assert_eq!(pictures.now(), [99]);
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
    pictures.act(9, input);
    assert_eq!(pictures.now(), [2]);
    assert!(pictures.seen(9, input).is_empty());
    assert_eq!(pictures.seen(8, waiting), [1]);
    // A cancel takes back no input that went through, nor what it outdated.
    pictures.cancelled(&call(9));
    pictures.cancelled(&call(2));
    assert!(pictures.now().is_empty());
}

/// One call's inputs say no more than its first, however many there are and
/// wherever a picture of another call comes in between.
#[test]
fn a_long_batch_pushes_no_picture_out() {
    let steps = 21;
    for sent_after in 0..=steps {
        let mut pictures = Pictures::default();
        let first = pictures.asked();
        pictures.take(1, first);
        let (waiting, batch) = (pictures.asked(), pictures.asked());
        let beside = pictures.asked();
        for step in 0..=steps {
            if step == sent_after {
                pictures.take(2, beside);
            }
            let own = if step == 0 { vec![1] } else { vec![] };
            assert_eq!(pictures.seen(9, batch), own, "{step}");
            if step < steps {
                pictures.act(9, batch);
            }
        }
        assert_eq!(pictures.seen(8, waiting), [1]);
        assert_eq!(pictures.now(), [2]);
        pictures.cancelled(&call(2));
        assert!(pictures.now().is_empty());
    }
}

/// Inputs of other calls can push out a picture, which is then unknown, but an
/// input pushed out is no picture.
#[test]
fn many_inputs_leave_only_a_picture_unknown() {
    let mut pictures = Pictures::default();
    let first = pictures.asked();
    pictures.take(1, first);
    let (waiting, batch) = (pictures.asked(), pictures.asked());
    pictures.act(9, batch);
    for id in 10..40 {
        let asked = pictures.asked();
        pictures.act(id, asked);
        assert!(pictures.now().is_empty());
    }
    pictures.act(9, batch);
    assert!(pictures.seen(9, batch).is_empty());
    assert_eq!(pictures.seen(8, waiting), [UNKNOWN]);
}
