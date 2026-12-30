//! Ring timers (IORING_OP_TIMEOUT futures).

use std::time::{Duration, Instant};

use iotgt::uring::ops::SharedFd;
use iotgt::uring::{QueueRuntime, RingConfig, ops};

#[test]
fn sleep_fires_close_to_deadline() {
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async {
        let start = Instant::now();
        ops::sleep(Duration::from_millis(50))
            .unwrap()
            .await
            .unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(45),
            "fired early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "fired far too late: {elapsed:?}"
        );
    });
}

#[test]
fn concurrent_sleeps_complete_in_order() {
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async {
        let long = tokio::task::spawn_local(async {
            ops::sleep(Duration::from_millis(60))
                .unwrap()
                .await
                .unwrap();
            Instant::now()
        });
        let short = tokio::task::spawn_local(async {
            ops::sleep(Duration::from_millis(10))
                .unwrap()
                .await
                .unwrap();
            Instant::now()
        });
        let t_long = long.await.unwrap();
        let t_short = short.await.unwrap();
        assert!(t_short < t_long, "short sleep should fire first");
    });
}

/// Sleeps that have ended by the time the thread parks must not keep it from
/// seeing that other ops have completed.
#[test]
fn zero_sleeps_do_not_hold_up_other_ops() {
    let rt = QueueRuntime::new(RingConfig::default()).unwrap();
    rt.block_on(async {
        let file = SharedFd::new(std::fs::File::open("/dev/zero").unwrap());
        let read = ops::read_at(&file, vec![1; 512].into(), 0).unwrap();
        let read = tokio::task::spawn_local(read);
        let start = Instant::now();
        while !read.is_finished() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "the read is stuck"
            );
            ops::sleep(Duration::ZERO).unwrap().await.unwrap();
        }
        let (res, buf) = read.await.unwrap();
        assert_eq!((res.unwrap(), buf), (512, vec![0; 512].into()));
    });
}
