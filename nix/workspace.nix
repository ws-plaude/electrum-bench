{
  lib,
  rustPlatform,
  pkg-config,
  openssl,
  sqlite,
}:
rustPlatform.buildRustPackage {
  pname = "electrum-bench-workspace";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../orchestrator
      ../bench-bwk
    ];
  };

  cargoLock = {
    lockFile = ../Cargo.lock;
    outputHashes = {
      "bwk-0.0.8" = "sha256-iUdaecsqBXQZYC5cPEGvyRB3nSlM4ZqSK06P9YJgu8E=";
    };
  };

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [
    openssl
    sqlite
  ];
}
