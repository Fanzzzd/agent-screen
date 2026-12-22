use super::*;
use alloc::collections::VecDeque;

#[test]
fn every_drag_sample_matches_physical_travel_across_scale_latency_and_source_changes() {
    for scale in [0.8, 1., 1.125, 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3., 4.] {
        for lag in 0..=32 {
            for hid_every in [0, 1, 2, 3, 4, 6] {
                for fraction in [1., 0.75] {
                    for includes_warp in [true, false] {
                        replay(scale, lag, hid_every, fraction, includes_warp);
                    }
                }
            }
        }
    }
}

fn replay(scale: f64, lag: u64, hid_every: usize, fraction: f64, includes_warp: bool) {
    let picture = Rect::new(
        0.,
        0.,
        AGENT_BOUNDS.width / scale,
        AGENT_BOUNDS.height / scale,
    );
    let geometry = PortalGeometry::new(7, 42, picture, AGENT_BOUNDS, 24., true);
    let mut portal = ViewerPortal::new();
    let start = picture.mid();
    let from = enter_at(&mut portal, geometry, start, 0);
    portal.step(down(0, from, 10), USERS);
    portal.grab_window(Rect::new(from.0 - 100., from.1 - 16., 480., 280.), from);

    let mut hardware = from;
    let mut pending = VecDeque::new();
    let mut expected = start;
    let mut ms = 20;
    let path = [
        (5., 3.),
        (6., -2.),
        (-2., 1.),
        (-4., -3.),
        (0., 0.),
        (-5., 1.),
    ];
    let intervals = [4, 5, 3, 2, 8, 10, 16];
    for (i, (dx, dy)) in path.into_iter().cycle().take(120).enumerate() {
        ms += intervals[i % intervals.len()];
        let previous = hardware;
        while let Some((_, at)) = pending.pop_front_if(|(when, _)| *when <= ms) {
            hardware = at;
        }
        let (dx, dy) = (dx * fraction, dy * fraction);
        hardware = (hardware.0 + dx, hardware.1 + dy);
        expected = (expected.0 + dx, expected.1 + dy);
        let delta = if includes_warp {
            (
                (hardware.0 - previous.0).round(),
                (hardware.1 - previous.1).round(),
            )
        } else {
            (dx.round(), dy.round())
        };
        let mut sample = drag(0, hardware, delta, ms);
        let device = hid_every != 0 && i % hid_every == 0;
        if device {
            sample.motion = PortalMotion::Relative((dx, dy));
        }
        let PortalStep::Route {
            surrogate,
            target,
            held: true,
        } = portal.step(sample, USERS)
        else {
            panic!("lost drag at sample {i}");
        };
        assert_close(surrogate, expected, 1e-6);
        assert_close(
            target,
            viewer_to_agent(expected, picture, AGENT_BOUNDS),
            1e-6,
        );
        if let Some(at) = portal.pointer_correction(sample.kind, sample.motion, hardware, || None) {
            pending.push_back((ms + lag, at));
            portal.note_pointer_warp(hardware, at, t(ms + lag));
        }
    }
    assert_close(portal.target().unwrap(), from, 1e-6);
}
