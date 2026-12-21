{
  stdenv,
  runCommand,
  writeShellScript,
  writeShellApplication,
  bash,
  nodejs_24,
  git,
  python3,
  cacert,
  coreutils,
  bluewallet,
}:
let
  version = "8.0.6";
  sandboxEnv = "${coreutils}/bin/env";

  # npm runs every script through this shell. Package bins start with
  # `#!/usr/bin/env`, which the build sandbox lacks, so the bins on PATH get
  # their env pointed at the store first; the build points them back.
  scriptShell = writeShellScript "npm-script-shell" ''
    IFS=: read -ra dirs <<< "$PATH"
    for dir in "''${dirs[@]}"; do
      [[ "$dir" == */node_modules/.bin ]] || continue
      for bin in "$dir"/*; do
        target="$(readlink -f "$bin")"
        if head -n 1 "$target" | grep -q '^#! */usr/bin/env '; then
          sed -i '1s|^\(#! *\)/usr/bin/env |\1${sandboxEnv} |' "$target"
        fi
      done
    done
    exec ${bash}/bin/sh "$@"
  '';

  # BlueWallet's node_modules as `npm ci` installs them, install scripts
  # included: its github: dependencies are built by their own `prepare`
  # script, which importNpmLock does not run. Fixed-output, so it may reach
  # the network.
  nodeModules = stdenv.mkDerivation {
    pname = "bluewallet-node-modules";
    inherit version;
    src = bluewallet;

    nativeBuildInputs = [
      nodejs_24
      git
      python3
    ];

    env = {
      GIT_SSL_CAINFO = "${cacert}/etc/ssl/certs/ca-bundle.crt";
      NODE_EXTRA_CA_CERTS = "${cacert}/etc/ssl/certs/ca-bundle.crt";
      REALM_DISABLE_ANALYTICS = "1";
      DO_NOT_TRACK = "1";
      npm_config_script_shell = scriptShell;
    };

    dontConfigure = true;
    # patchShebangs would point the scripts at the store, which a
    # fixed-output derivation must not reference.
    dontFixup = true;

    buildPhase = ''
      runHook preBuild
      export HOME="$TMPDIR"
      npm ci --no-audit --no-fund
      grep -rlF '${sandboxEnv} ' node_modules \
        | xargs -r sed -i '1s|^\(#! *\)${sandboxEnv} |\1/usr/bin/env |'
      # node-gyp build trees embed store paths and build timestamps. Every
      # native module here falls back to pure JS without them.
      find node_modules -path '*/build/config.gypi' -printf '%h\n' | xargs rm -rf
      runHook postBuild
    '';

    installPhase = ''
      runHook preInstall
      mkdir -p "$out"
      mv node_modules "$out/"
      runHook postInstall
    '';

    outputHashMode = "recursive";
    outputHashAlgo = "sha256";
    outputHash = "sha256-0mHF6HKgSFvjRzz6q2+YC0euDVf2ebVeaGfw8PYtf2E=";
  };

  # BlueWallet's tree with the runner in its tests, where its jest config
  # finds it. node_modules stays a directory named so in its own store path:
  # the jest config matches module paths on it.
  tree = runCommand "bluewallet-${version}" { } ''
    cp -r ${bluewallet} "$out"
    chmod -R u+w "$out"
    ln -s ${nodeModules}/node_modules "$out/node_modules"
    mkdir -p "$out/tests/bench"
    cp ${../runners/bluewallet/bench-runner.test.ts} "$out/tests/bench/bench-runner.test.ts"
  '';
in
writeShellApplication {
  name = "bench-bluewallet";
  runtimeInputs = [
    nodejs_24
    coreutils
  ];
  runtimeEnv.BLUEWALLET_DIR = tree;
  passthru = { inherit version; };
  text = builtins.readFile ../runners/bluewallet/bench-bluewallet.sh;
}
