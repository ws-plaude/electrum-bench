{
  rustPlatform,
  pkg-config,
  openssl,
  bwk,
}:
rustPlatform.buildRustPackage {
  pname = "bwk-mitm";
  version = "0.0.1";
  src = bwk;

  # bwk is a library and does not track a Cargo.lock, so the bench keeps one.
  cargoLock = {
    lockFile = ./bwk-mitm.Cargo.lock;
    outputHashes = {
      "backend-blindbit-v1-0.1.0" = "sha256-6KUDDKTfTHdRMgydHRfPwgSV6zZFiuwr/9umApeB6JY=";
      "bipqr-0.0.1" = "sha256-OgRETlcT7qHg1IVIYx9F4blgDnOT2+k23NdAqC9/WyQ=";
      "blindbitd-0.0.1" = "sha256-XfO7P9uVLbw8mpiqLZbUoKw8XsxqM1MyeBuq6TKeZ24=";
      "electrsd-0.29.0" = "sha256-kpma4FwkvZxjvVlN/9TnpmWpABkN3iNgQZUtFNp65IM=";
    };
  };
  postPatch = ''
    ln -s ${./bwk-mitm.Cargo.lock} Cargo.lock
  '';

  cargoBuildFlags = [
    "-p"
    "bwk-mitm"
  ];
  cargoTestFlags = [
    "-p"
    "bwk-mitm"
  ];

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ openssl ];
}
