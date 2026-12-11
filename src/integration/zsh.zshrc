# hydroterm shell integration (auto-generated)
# Restore the user's original ZDOTDIR before sourcing their .zshrc so
# child processes and .zlogin never see the hydroterm cache directory.
if [[ -n ${HYDROTERM_ORIG_ZDOTDIR+x} ]]; then
  ZDOTDIR=$HYDROTERM_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
unset HYDROTERM_ORIG_ZDOTDIR
if [[ -f ${ZDOTDIR:-$HOME}/.zshrc ]]; then
  builtin source -- "${ZDOTDIR:-$HOME}/.zshrc"
fi
__hydro_markA=$'%{\e]133;A;cl=line;redraw=last\a%}'
__hydro_markS=$'%{\e]133;P;k=s\a%}'
__hydro_markB=$'%{\e]133;B\a%}'
__hydro_precmd() {
  builtin local s=$?
  builtin printf '\e]133;D;%s\e\\\e]7;file://%s%s\e\\' "$s" "$HOST" "$PWD"
  if [[ -o prompt_percent ]]; then
    # Start each cycle from the pre-mark PS1 so a theme's edits stick.
    if [[ -n ${__hydro_marked_ps1+x} && $PS1 == $__hydro_marked_ps1 ]]; then
      PS1=$__hydro_saved_ps1
      PS2=$__hydro_saved_ps2
    fi
    __hydro_saved_ps1=$PS1
    __hydro_saved_ps2=$PS2
    # A trailing bare % would fuse with the mark's %{ into an escape.
    [[ $PS1 == *[^%]% || $PS1 == % ]] && PS1=$PS1%
    PS1=${__hydro_markA}${PS1}${__hydro_markB}
    [[ $PS1 == *$'\n'* ]] && PS1=${PS1//$'\n'/$'\n'$__hydro_markS}
    [[ $PS2 == *[^%]% || $PS2 == % ]] && PS2=$PS2%
    PS2=${__hydro_markS}${PS2}${__hydro_markB}
    __hydro_marked_ps1=$PS1
  else
    builtin printf '\e]133;A;cl=line;redraw=last\a'
  fi
}
__hydro_preexec() { builtin printf '\e]133;C\e\\' }
precmd_functions+=(__hydro_precmd)
preexec_functions+=(__hydro_preexec)
functions[zle-line-init]="
  if [[ \$PS1 != *$'%{\\e]133;A'* ]]; then builtin printf '\e]133;P;k=i\a\e]133;B\a'; fi
"${functions[zle-line-init]-}
zle -N zle-line-init 2>/dev/null
