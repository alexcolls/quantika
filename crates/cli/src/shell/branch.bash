# quantika-cli's: the git branch after the directory in the prompt, for wherever the shell is. It
# runs from PROMPT_COMMAND before each prompt. Prompts that show git already, or no directory,
# are left as they are.
# x and Enter closes the terminal, unless x is something of yours already.
type x >/dev/null 2>&1 || alias x=exit
# The branch, or the commit when there's none: symbolic-ref fails with 1 there, and with 128
# outside a repository.
_quantika_b=$(command git --no-optional-locks symbolic-ref --short -q HEAD 2>/dev/null)
(($? == 1)) && _quantika_b=$(command git --no-optional-locks rev-parse --short -q HEAD 2>/dev/null)
case $PS1 in
*_quantika_b* | *git* | *starship*) ;;
*)
  # The directory (\w or \W), the \[…\] styles right after it and the bracket that may close it.
  _quantika_dir='\\[wW]((\\\[([^\\]|\\[^]])*\\\])*)(\]?)'
  _quantika_esc='\\\[([^\\]|\\[^]])*\\\]'
  _quantika_head= _quantika_rest=$PS1
  while [[ $_quantika_rest =~ $_quantika_dir ]]; do
    _quantika_x=${_quantika_rest%%"${BASH_REMATCH[0]}"*}${BASH_REMATCH[0]}
    _quantika_head+=$_quantika_x
    _quantika_rest=${_quantika_rest:${#_quantika_x}}
    _quantika_close=${BASH_REMATCH[4]}
    # A directory inside \[…\] is in a literal escape, such as a window title.
    _quantika_x=${_quantika_head//'\['/}
    _quantika_open=$(((${#_quantika_head} - ${#_quantika_x}) / 2))
    _quantika_x=${_quantika_head//'\]'/}
    (((${#_quantika_head} - ${#_quantika_x}) / 2 < _quantika_open)) && continue
    # The branch in the footer's magenta, then the color the prompt had back.
    _quantika_restore='\[\e[39m\]' _quantika_x=$_quantika_head
    while [[ $_quantika_x =~ $_quantika_esc ]]; do
      _quantika_restore=${BASH_REMATCH[0]}
      _quantika_x=${_quantika_x#*"${BASH_REMATCH[0]}"}
    done
    # After a bracket, as in Kali's -[~/dir], another one: -[branch].
    [[ -n $_quantika_close ]] && _quantika_x=- || _quantika_x=' '
    PS1=$_quantika_head'${_quantika_b:+'$_quantika_x'[}\[\e[95m\]${_quantika_b}'$_quantika_restore'${_quantika_b:+]}'$_quantika_rest
    break
  done
  unset _quantika_dir _quantika_esc _quantika_head _quantika_rest _quantika_x _quantika_close _quantika_open _quantika_restore
  ;;
esac
