{
  fetchurl,
  writeShellApplication,
  stdenv,
  python313,
}:
let
  version = "0.78.2";
  green-gdk = python313.pkgs.buildPythonPackage {
    pname = "green_gdk";
    inherit version;
    format = "wheel";
    src = fetchurl {
      url = "https://github.com/Blockstream/gdk/releases/download/release_${version}/green_gdk-${version}-cp313-cp313-manylinux_2_28_x86_64.whl";
      sha256 = "e8cef385960c973cac63f4c454b5268d37a8164a6359a1c11f369cee41e7f55a";
    };
    # autoPatchelf rewrites the rpath of its 39 MB .so, which then crashes in
    # its static init: left unpatched, libstdc++ comes from LD_LIBRARY_PATH.
    dontUsePythonImportsCheck = true;
  };
  python = python313.withPackages (_: [ green-gdk ]);
in
writeShellApplication {
  name = "bench-gdk";
  text = ''
    export LD_LIBRARY_PATH=${stdenv.cc.cc.lib}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
    exec ${python}/bin/python3 -I ${../runners/gdk/bench_gdk.py} "$@"
  '';
  passthru = { inherit version; };
  # GDK ships no Linux wheel for other architectures.
  meta.platforms = [ "x86_64-linux" ];
}
