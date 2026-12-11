# hydroterm shell integration (auto-generated)
# Chain-source the user's .zshenv with their original ZDOTDIR, then keep
# ZDOTDIR pointed at the integration directory only while interactive or
# login startup still needs to source .zprofile/.zshrc/.zlogin.
__hydro_zdotdir=$ZDOTDIR
if [[ -n ${HYDROTERM_ORIG_ZDOTDIR+x} ]]; then
  ZDOTDIR=$HYDROTERM_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
if [[ -f ${ZDOTDIR:-$HOME}/.zshenv ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zshenv"
fi
if [[ -o rcs && (-o interactive || -o login) ]]; then
  if [[ -n ${ZDOTDIR+x} ]]; then
    HYDROTERM_ORIG_ZDOTDIR=$ZDOTDIR
  else
    unset HYDROTERM_ORIG_ZDOTDIR
  fi
  ZDOTDIR=$__hydro_zdotdir
else
  unset HYDROTERM_ORIG_ZDOTDIR
fi
unset __hydro_zdotdir
