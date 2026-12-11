# hydroterm shell integration (auto-generated)
# Chain-source the user's .zprofile (e.g. Homebrew PATH) while keeping
# ZDOTDIR pointed at the integration directory until .zshrc/.zlogin runs.
__hydro_zdotdir=$ZDOTDIR
if [[ -n ${HYDROTERM_ORIG_ZDOTDIR+x} ]]; then
  ZDOTDIR=$HYDROTERM_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
if [[ -f ${ZDOTDIR:-$HOME}/.zprofile ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zprofile"
fi
if [[ -n ${ZDOTDIR+x} ]]; then
  HYDROTERM_ORIG_ZDOTDIR=$ZDOTDIR
else
  unset HYDROTERM_ORIG_ZDOTDIR
fi
ZDOTDIR=$__hydro_zdotdir
unset __hydro_zdotdir
