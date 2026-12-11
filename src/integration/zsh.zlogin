# hydroterm shell integration (auto-generated)
# Fallback shim for non-interactive login shells where .zshrc did not run:
# restore ZDOTDIR and chain-source the user's .zlogin.
if [[ -n ${HYDROTERM_ORIG_ZDOTDIR+x} ]]; then
  ZDOTDIR=$HYDROTERM_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
unset HYDROTERM_ORIG_ZDOTDIR
if [[ -f ${ZDOTDIR:-$HOME}/.zlogin ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zlogin"
fi
