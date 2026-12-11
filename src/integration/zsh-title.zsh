# shell-integration-features: title — drive window/tab title from prompt and command.
__hydro_title_precmd() {
  builtin print -Pn '\e]2;%n@%m:%~\a'
}
__hydro_title_preexec() {
  builtin local title=${1//[$'\r\n\e\a']/ }
  builtin printf '\e]2;%s\a' "$title"
}
precmd_functions+=(__hydro_title_precmd)
preexec_functions+=(__hydro_title_preexec)
