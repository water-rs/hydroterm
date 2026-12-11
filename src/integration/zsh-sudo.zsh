# shell-integration-features: sudo — keep the terminal's env under sudo.
sudo() {
  if [[ -n ${TERMINFO+x} ]]; then
    command sudo TERM="$TERM" TERMINFO="$TERMINFO" "$@"
  else
    command sudo TERM="$TERM" "$@"
  fi
}
