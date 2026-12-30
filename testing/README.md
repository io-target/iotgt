# VM test runner

`common/runner.sh` (boots a kernel under virtme-ng and runs one guest script)
and `common/vt.sh` (the in-guest helper library) are copies of the
project-independent VM runner; the library has no VM tests yet, so nothing
here calls them. The real suites, and the runner's documentation, live in
the `testing/` directory of the `iotgt-nvme` repository
([`testing/README.md`](https://github.com/io-target/iotgt-nvme/blob/main/testing/README.md)).

`tlc.sh` is not part of the runner: it checks the TLA+ models beside the code
(`src/` and `iotgt-io/src/`), and replays traces of the real code against them
([`docs/architecture.md`](../docs/architecture.md) §1.1, §4.1, §5.2).
