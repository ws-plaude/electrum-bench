{
  writeShellApplication,
  sparrow,
  xvfb,
  tmux,
  jq,
  coreutils,
  gnugrep,
}:
writeShellApplication {
  name = "sparrow-runner";
  runtimeInputs = [
    sparrow
    xvfb
    tmux
    jq
    coreutils
    gnugrep
  ];
  text = builtins.readFile ../runners/sparrow/sparrow-runner.sh;
}
