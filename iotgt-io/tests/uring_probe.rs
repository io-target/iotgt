//! The running kernel must support everything the data path relies on.

#[test]
fn kernel_supports_the_data_path() {
    let features = iotgt_io::probe().expect("io_uring probe failed");
    eprintln!("io_uring features: {features:?}");
    assert!(
        features.data_path_ok(),
        "kernel lacks required io_uring features: {features:?}"
    );
}

#[test]
#[cfg_attr(iotgt_compio, ignore = "no zero-copy send")]
fn sendmsg_zc_supported_on_project_floor() {
    let features = iotgt_io::probe().unwrap();
    // SENDMSG_ZC is kernel 6.1+; the project floor is 6.15.
    assert!(features.sendmsg_zc);
}
