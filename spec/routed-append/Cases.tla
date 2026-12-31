------------------------------- MODULE Cases -------------------------------
(* The call orders that the configurations use. *)
EXTENDS RoutedAppend

Two == {"a", "b"}
Three == {"a", "b", "c"}

Apart == [p \in Procs |-> p]          \* each process opened the file itself
Copied == [p \in Procs |-> "one"]     \* dup, fork or exec: one description

AllAppend == [d \in Descs |-> TRUE]
OnlyA == [d \in Descs |-> d = "a"]
NoneAppend == [d \in Descs |-> FALSE]

Writes == [p \in Procs |-> <<"write", "write">>]
Nothing == [p \in Procs |-> << >>]     \* an open and no call
Single == [p \in Procs |-> <<"write">>]
Large == [p \in Procs |-> IF p = "a" THEN <<"big", "write">> ELSE <<"write", "big">>]
\* a appends; b writes at offset 0, cuts the file, writes again.
Mixed == [p \in Procs |-> IF p = "a" THEN <<"write", "zero", "write">>
                          ELSE <<"write", "cut", "write">>]
\* pwrite, a write of no bytes and lseek on an append descriptor.
Edges == [p \in Procs |-> IF p = "a" THEN <<"pwrite", "write", "rewind", "zero">>
                          ELSE <<"write", "pwrite">>]
\* a turns O_APPEND on and off for a description that b shares.
Flags == [p \in Procs |-> IF p = "a" THEN <<"add", "write", "drop", "rewind">>
                          ELSE <<"write", "write">>]
=============================================================================
