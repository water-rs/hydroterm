# macOS login startup when bash is launched via --rcfile (bash ignores
# --rcfile if -l/--login is passed): source /etc/profile and the first
# existing user login profile before bash.bashrc.
[ -f /etc/profile ] && . /etc/profile
if [ -f "$HOME/.bash_profile" ]; then
  . "$HOME/.bash_profile"
elif [ -f "$HOME/.bash_login" ]; then
  . "$HOME/.bash_login"
elif [ -f "$HOME/.profile" ]; then
  . "$HOME/.profile"
fi
