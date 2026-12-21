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
      "bwk-0.0.8" = "sha256-2Hsv6YbPHS0hUYSUHRDhoUoCjQwlYgcQyDeJ3qVsfic=";
    };
  };

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [
    openssl
    sqlite
  ];
}
