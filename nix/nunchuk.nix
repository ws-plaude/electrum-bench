{
  lib,
  stdenv,
  fetchFromGitHub,
  cmake,
  ninja,
  pkg-config,
  autoconf,
  automake,
  libtool,
  python3,
  boost186,
  libevent,
  openssl,
  libnunchuk,
}:
let
  # The submodules libnunchuk builds from, at the revisions its tree pins,
  # nested ones after their parent. contrib/openssl is left out: the build
  # links the system OpenSSL.
  submodules = [
    {
      path = "contrib/bitcoin";
      # A nunchuk fork commit, under a bitcoin/bitcoin URL in .gitmodules.
      src = fetchFromGitHub {
        owner = "nunchuk-io";
        repo = "bitcoin";
        rev = "3470cc21becdc9ce14b27ff4be134d1032524d6b";
        hash = "sha256-+wmTUkN6QjxLn3Uk0OSdiOs4wJEwJ5Ja3qeTSvEjpBE=";
      };
    }
    {
      path = "contrib/bc-ur-cpp";
      src = fetchFromGitHub {
        owner = "nunchuk-io";
        repo = "bc-ur-cpp";
        rev = "000a645571306f252a112c1fe98b885a16c39a33";
        hash = "sha256-QF3OX9NbVH2+HwlIjPeNWSIERkyIQultnm/acNE73Ro=";
      };
    }
    {
      path = "contrib/trezor-firmware";
      src = fetchFromGitHub {
        owner = "trezor";
        repo = "trezor-firmware";
        rev = "b957dfbddb4222c5f9e573f3d4dc21fcbc6ff3a9";
        hash = "sha256-7iNgg46h1I8EsLcFxdBTThSdw2/NrXvGjLVYrfHL6+0=";
      };
    }
    {
      path = "contrib/bc-ur-2";
      src = fetchFromGitHub {
        owner = "bakaoh";
        repo = "bc-ur";
        rev = "9a21a885b2b49d56eb2b0b2f81551daab2838ef8";
        hash = "sha256-SExUK/jlEX0+Eg4mBEIhAryKoXj7C35VVA2VV4BJ4Ko=";
      };
    }
    {
      path = "contrib/tap-protocol";
      src = fetchFromGitHub {
        owner = "nunchuk-io";
        repo = "tap-protocol";
        rev = "cc82e23a030748a7529a61386b74dec5c6e16e42";
        hash = "sha256-vYDG+9YG1GD0TW8g8q3HSCZTgkFYJBU09DDr2eES4rw=";
      };
    }
    {
      path = "contrib/bbqr-cpp";
      src = fetchFromGitHub {
        owner = "nunchuk-io";
        repo = "bbqr-cpp";
        rev = "e1b68da3699c971fd8850e433dcc394bd5ded060";
        hash = "sha256-50BokvKBQwK8OBPDmzxUOOtpqBVMqALbprFmTupmO8o=";
      };
    }
    {
      path = "contrib/bbqr-cpp/contrib/zlib";
      src = fetchFromGitHub {
        owner = "madler";
        repo = "zlib";
        rev = "51b7f2abdade71cd9bb0e7a373ef2610ec6f9daf";
        hash = "sha256-TkPLWSN5QcPlL9D0kc/yhH0/puE9bFND24aj5NVDKYs=";
      };
    }
    {
      path = "contrib/libwally-core";
      src = fetchFromGitHub {
        owner = "ElementsProject";
        repo = "libwally-core";
        rev = "9e8f9459d471cf854d56f3f31ff341ed02458bb1";
        hash = "sha256-Rajgwrr+9KVGXEJcUjLh8YiHAqHoeqG0wN/E7BOMsD4=";
      };
    }
    {
      path = "contrib/libwally-core/src/secp256k1";
      src = fetchFromGitHub {
        owner = "BlockstreamResearch";
        repo = "secp256k1-zkp";
        rev = "6152622613fdf1c5af6f31f74c427c4e9ee120ce";
        hash = "sha256-j0mQ5DokdQz3JZRnBN7/jr3ZxBYKNDraL0jbarmzWiM=";
      };
    }
  ];
in
# The runner of runners/nunchuk, built against libnunchuk.
stdenv.mkDerivation {
  pname = "bench-nunchuk";
  version = "0-unstable-${libnunchuk.shortRev}";
  src = libnunchuk;

  postUnpack = lib.concatMapStrings (submodule: ''
    rm -rf $sourceRoot/${submodule.path}
    cp -r ${submodule.src} $sourceRoot/${submodule.path}
    chmod -R u+w $sourceRoot/${submodule.path}
  '') submodules;

  # - libnunchuk always starts a Liquid synchronizer, on 127.0.0.1:50001 when
  #   no Liquid server is set: start it only when one is.
  # - It starts the Bitcoin sync in MakeNunchuk, so ONLINE can come before the
  #   runner listens: start it when a connection listener is registered.
  # - The sync thread queues requests while the connection's thread writes
  #   them, so a request queued as the connection opens can go out twice and
  #   its second answer kills the connection's thread: queue them on that
  #   thread.
  patches = [ ./nunchuk.patch ];

  nativeBuildInputs = [
    cmake
    ninja
    pkg-config
    autoconf
    automake
    libtool
    # libwally's configure checks for distutils.
    (python3.withPackages (p: [ p.setuptools ]))
  ];
  # Boost 1.87 dropped io_service, which libnunchuk uses.
  buildInputs = [
    boost186
    libevent
    openssl
  ];

  # libnunchuk links the libwallycore.a of an in-tree autotools build.
  preConfigure = ''
    (
      cd contrib/libwally-core
      sh tools/autogen.sh
      ./configure --disable-swig-java --disable-swig-python --enable-static \
        --disable-shared --disable-tests --with-pic
      make -j$NIX_BUILD_CORES
    )
    cmakeFlagsArray+=("-DLIBNUNCHUK_DIR=$PWD")
    cp -r ${../runners/nunchuk} bench-runner
    chmod -R u+w bench-runner
    cd bench-runner
  '';

  cmakeFlags = [
    # contrib/sqlite still asks for a CMake older than 3.5.
    "-DCMAKE_POLICY_VERSION_MINIMUM=3.5"
    # libnunchuk forces OPENSSL_USE_STATIC_LIBS, nixpkgs ships it shared.
    "-DOPENSSL_INCLUDE_DIR=${openssl.dev}/include"
    "-DOPENSSL_CRYPTO_LIBRARY=${lib.getLib openssl}/lib/libcrypto.so"
    "-DOPENSSL_SSL_LIBRARY=${lib.getLib openssl}/lib/libssl.so"
  ];

  installPhase = ''
    install -Dm755 bench-nunchuk $out/bin/bench-nunchuk
  '';
}
