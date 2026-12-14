#!/bin/bash -pu
case $- in *p*u*|*u*p*) ;; *) exit 91;; esac
[[ $TOKEN = twin && $PWD = "$EXPECT" && $# = 3 && $2 = 'two words' && $3 = end ]] || exit 92
if [[ $1 = action ]]; then echo 'twinsign: fd7' >&7 || exit 93; fi
printf 'twinsign: child %s %s env=%s cwd=%s\n' "$0" "$1" "$TOKEN" "$PWD"
exit 37
