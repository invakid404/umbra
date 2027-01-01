------------------------------- MODULE Cases -------------------------------
(* The programs that the configurations launch. *)
EXTENDS TwinIdentity

Plain == {App("p")}
Linked == {App("p"), App("l")}
SameBytes == {App("p"), App("q")}
All == {App("p"), App("q"), App("l")}
Colliding == {App("p"), AppRec}
=============================================================================
