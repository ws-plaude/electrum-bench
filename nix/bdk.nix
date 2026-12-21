{
  lib,
  rustPlatform,
  pkg-config,
  sqlite,
}:
# bench-bdk is a workspace of its own: bdk_wallet's rusqlite cannot share a
# lock with bwk's.
rustPlatform.buildRustPackage {
  pname = "bench-bdk";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ../bench-bdk;
    fileset = lib.fileset.unions [
      ../bench-bdk/Cargo.toml
      ../bench-bdk/Cargo.lock
      ../bench-bdk/src
    ];
  };

  cargoLock.lockFile = ../bench-bdk/Cargo.lock;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ sqlite ];
}
