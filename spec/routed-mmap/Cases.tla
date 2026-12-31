------------------------------- MODULE Cases -------------------------------
(* The call orders that the configurations use. *)
EXTENDS RoutedMmap
Two == {"a", "b", "c"}
Trio(x, y, z) == [p \in Procs |-> IF p = "a" THEN x ELSE IF p = "b" THEN y ELSE z]
Pair(x, y) == Trio(x, y, << >>)
O(o) == <<o, 1>>
\* a stores through a shared mapping; b writes the same page and syncs.
Shared == Pair(<<O("mapS"), <<"store", 2>>, <<"store", 3>>, O("sync"), <<"store", 1>> >>, <<O("read"), O("write"), O("fsync")>>)
\* A read mapping on a read-write descriptor becomes writable; nobody syncs.
Raised == Pair(<<O("mapRW"), O("raise"), <<"store", 2>>, O("unmap")>>, <<O("mapR"), O("read")>>)
\* One store, no other writer: only the store's last bytes can show a loss.
StoreOnly == Pair(<<O("mapS"), O("store"), O("unmap")>>, << >>)
ReaderSyncs == Pair(<<O("mapS"), <<"store", 1>>, <<"store", 3>> >>, <<O("mapR"), O("sync")>>)
\* a stores into a byte again while b's send of that byte is on its way.
StoreAgain == Pair(<<O("mapS"), O("store"), O("store"), O("store")>>, <<O("fsync")>>)
\* a's child inherits a mapping that is moved before Umbra has met the child.
ForkMoves == Pair(<<O("mapR"), O("fork"), O("write")>>, <<O("born"), O("read")>>)
ForkStores == Pair(<<O("mapRW"), O("raise"), O("fork"), O("unmap")>>, <<O("born"), <<"store", 2>>, O("unmap")>>)
ForkPrivate == Pair(<<O("mapPW"), O("fork"), <<"pstore", 1>> >>, <<O("born"), <<"pstore", 2>> >>)
SamePage == Pair(<<O("mapS"), <<"store", 2>> >>, << <<"write", 1>>, <<"write", 1>> >>)
\* b holds a read mapping of the unchanged file while a changes it.
ReadThenWrite == Pair(<<O("write"), <<"write", 3>>, O("read")>>, <<O("mapR"), O("unmap"), O("mapR")>>)
UnmapThenWrite == Pair(<<O("mapR"), O("unmap"), O("write")>>, << >>)
OnlyChanged == Pair(<<O("write"), O("mapR"), <<"write", 3>> >>, << >>)
Odd == Pair(<<O("mapOdd")>>, <<O("read")>>)
PrivateStores == Pair(<<O("mapS"), <<"store", 1>>, <<"store", 3>> >>, <<O("mapPW"), <<"pstore", 1>>, O("read"), O("mapP")>>)
PrivateWrites == Pair(<<O("write"), <<"write", 3>> >>, <<O("mapP"), O("read")>>)
\* Both hold the host file, and a third step changes it.
BothRead == Pair(<<O("mapR"), O("write"), O("read")>>, <<O("mapR"), O("fork"), O("unmap")>>)
ViewThenPrivate == Pair(<<O("mapS"), O("mapPW"), O("pstore"), O("sync")>>, << >>)
\* b forks at any point while a's change holds one program after another.
ThreeRead == Trio(<<O("write")>>, <<O("mapR"), O("fork"), O("unmap")>>, <<O("born"), O("unmap")>>)
TwoHolders == Trio(<<O("write"), O("read")>>, <<O("mapR")>>, <<O("mapR"), O("read")>>)
Denied == Pair(<<O("mapR"), O("raise"), O("store")>>, <<O("mapP"), O("praise"), O("pstore")>>)
DeniedChanged == Pair(<<O("write"), O("mapR"), O("raise"), O("store")>>, << >>)
OneLoan == Pair(<<O("mapR")>>, <<O("write")>>)
SyncOnce == Pair(<<O("mapS"), O("store"), O("sync")>>, << >>)
\* One page is synced while the other has stores; the run end sends the rest.
OnePage == Pair(<<O("mapS"), <<"store", 1>>, <<"store", 3>>, O("syncP")>>, <<O("mapR"), <<"write", 2>> >>)
\* A sync of other memory; a second thread can put the file there.
SyncOther == Pair(<<O("mapS"), O("store"), O("syncO")>>, << >>)
PrivateOnly == Pair(<<O("mapPW"), <<"pstore", 1>> >>, <<O("mapP"), O("read")>>)
=============================================================================
