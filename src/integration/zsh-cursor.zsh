# shell-integration-features: cursor — bar while editing, default at exec.
__hydro_cursor_precmd() {
  builtin printf '\e[5 q'
}
__hydro_cursor_preexec() {
  builtin printf '\e[0 q'
}
precmd_functions+=(__hydro_cursor_precmd)
preexec_functions+=(__hydro_cursor_preexec)
