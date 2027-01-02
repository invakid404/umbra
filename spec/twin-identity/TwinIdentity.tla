--------------------------- MODULE TwinIdentity ---------------------------
(* A program runs from a signed copy, its twin. What the program is told     *)
(* about its own location, and what it finds beside that location, must be  *)
(* what the original would be told and would find. See README.md.           *)
EXTENDS Naturals, Sequences

CONSTANTS
  Runs,            \* the runs that launch a program: 1, or 1 and 2
  Firsts,          \* paths the first two launches may name
  Restores,        \* "none", "path" or "all": what is put back before the loader runs
  BeforeLoader,    \* the startup strings are put back before the loader reads them
  PerLaunch,       \* the original travels with the launch, not with the twin
  Handoff,         \* the sandbox helper's exec is matched with the launch it serves
  HelperChecked,   \* the helper must exec exactly the prepared program
  Room,            \* the exec string is made long enough for the original path
  WholeEntry,      \* a startup entry is read with its name, not only up to a path's length
  OneFile,         \* the file opened at the start is the one hashed, copied and named
  KernelFrom,      \* "kernel", "string" or "held": who answers for the running file
  Lookup,          \* the held file's name is read, then "file": is the file gone;
                   \* "name": is there still a file of that name; "none": no check
  AnswersFrom,     \* "load" or "main": from when questions are answered for the original
  AtReturn,        \* a question is answered for the process that has the number at the return
  SaysMoved,       \* "no such file" is only said of a process that still runs the program
  Deadline,        \* the time for the run's reply is checked; assumes that the supervisor calls again
  AsksRun,         \* the run is asked whether it still sees the original
  KernelFirst,     \* the kernel refuses a bad question before the run is asked
  Inherits,        \* a forked child keeps its parent's launch record
  AtExec,          \* the record changes when an exec happened, not when it was asked for
  Releases,        \* the held file is closed when its process ends
  SelfCheck,       \* a twin that is launched by its own path is used as it is
  RecordsApart,    \* records are kept where no program can have the same name
  Publish,         \* "over": rename over; "new": only a free name, same bytes adopted
  OtherBytes,      \* "over", "refuse" or "aside": a name that holds other bytes
  LoserWaits,      \* a launch that finds a twin without a record waits for it
  Beside,          \* "nothing", or "links" to the files beside the first original
  SaysMissing,     \* a startup entry that is missing ends the run by name
  AsksLoader,      \* "never", "later" or "always": is the run asked about a library
  Resolves,        \* a library is only skipped if its own name and what it leads to are the system's
  Damaged,         \* the folders of p/app that start with other bytes in them
  Outside,         \* what something outside the run may do once to p/app
  InRun,           \* what the run may do once to its view of p/app
  Library,         \* what the run may do once to the library beside p/app
  Questions,       \* questions about a running program are modelled step by step
  Ends,            \* a program may end, and its process id be used again
  MayFail,         \* an exec may fail, a startup entry be missing, the helper go astray
  MayStop          \* a run may end between publishing a twin and its record

Slots == {1, 2, 3}        \* the first programs of two runs, and one sibling
None == "none"
Path(d, n) == [dir |-> d, name |-> n]
NoPath == Path(None, None)
App(d) == Path(d, "app")
AppRec == Path("p", "app.sha256")   \* a program may have this name, with the bytes of p/app

(* ------------------------------- Native layer ------------------------------- *)
(* Each rule names the check-program case, or the native check, that shows it. *)
Follow(x) == IF x.dir = "l" THEN App("p") ELSE x                   \* link-paths: realpath(own)
Bytes(x) == IF x.name = "sib" THEN (IF x.dir = "q" THEN "z" ELSE "y") ELSE "x"  \* build.sh: cmp plain/app other/app
HasSibling(d) == d \in {"p", "q"}                                  \* plain-list, link-list
Long(x) == x.dir = "q"                                             \* edges: spawn length 1021 to 1023
NativeOwn(x) == x                                                  \* link-paths: _NSGetExecutablePath
NativeLoaded(x) == Follow(x)                                       \* link-paths: image 0 name, dladdr
(* away-rename, replaced, away-unlink, and the outside checks: a rename is      *)
(* followed, another file under the name changes nothing, a removal is ENOENT.  *)
Now(x, place, seen) ==
  IF Follow(x) # App("p") THEN Follow(x)
  ELSE CASE place = "removed" \/ seen = "removed" -> NoPath
         [] place = "renamed" -> Path("p", "new")
         [] OTHER -> App("p")
NativeSibling(x) == IF HasSibling(Follow(x).dir) THEN Follow(x).dir ELSE None  \* link-spawn, plain-same
NativeLibrary(x, library) ==                                       \* lib-same, lib-changed, lib-gone
  CASE Follow(x).dir = "p" -> library
    [] Follow(x).dir = "q" -> "host"

(* ------------------------------- Umbra layer -------------------------------- *)
TwinPath(b, n) == Path("t-" \o b, n)
IsTwin(x) == x.dir \in {"t-x", "t-y", "t-z", "t-xs", "t-ys", "t-zs"}
Digests == {"x", "y", "z", "xs", "ys", "zs"}
Folders == {"main", "own"}
Names == {"app", "app.sha256"}
File(x) == IF x.name = "app.sha256" THEN "app.sha256" ELSE "app"

VARIABLES
  cache,      \* digest, folder, name -> [gen, good, ready]: the file, its bytes and its record
  first,      \* digest -> the original of the launch that made the main folder
  slot,       \* slot -> the launch it holds
  place,      \* p/app outside the run: "here", "renamed", "removed" or "replaced"
  seen,       \* p/app in the run's view: "here", "removed" or "replaced"
  library,    \* the library beside p/app in the run's view: "host", "changed" or "missing"
  asked,      \* one question about a running program
  happened,   \* causes that really occurred
  wrong,      \* the kinds of answer that differed from the native one
  replaced,   \* a twin was replaced while a program ran from it
  mixed       \* a program runs bytes of one file and is named after another

vars == <<cache, first, slot, place, seen, library, asked, happened, wrong, replaced, mixed>>
world == <<place, seen, library>>

(* The image a process runs, and the same as Umbra's record has it.            *)
NoImage == [native |-> NoPath, orig |-> NoPath, twin |-> NoPath]
Empty == [pc |-> "idle", native |-> NoPath, orig |-> NoPath, ask |-> NoPath, digest |-> None,
          folder |-> "main", own |-> NoPath, loaded |-> NoPath, nloaded |-> NoPath, helper |-> FALSE,
          hops |-> 0, failed |-> FALSE, held |-> FALSE, pid |-> 0, why |-> None,
          image |-> NoImage, known |-> NoImage, main |-> TRUE]
NoQuestion == [step |-> None, kind |-> None, target |-> 1, pid |-> 0, asker |-> None, early |-> FALSE,
               alias |-> FALSE, from |-> NoImage, text |-> NoPath, got |-> NoPath, could |-> {}]

Init ==
  /\ cache = [d \in Digests |-> [f \in Folders |-> [n \in Names |->
       IF d = "x" /\ n = "app" /\ f \in Damaged THEN [gen |-> 1, good |-> FALSE, ready |-> FALSE]
       ELSE [gen |-> 0, good |-> TRUE, ready |-> FALSE]]]]
  /\ first = [d \in Digests |-> NoPath]
  /\ slot = [s \in Slots |-> Empty]
  /\ place = "here" /\ seen = "here" /\ library = "host"
  /\ asked = NoQuestion /\ happened = {}
  /\ wrong = {} /\ replaced = FALSE /\ mixed = FALSE

Running(s) == slot[s].pc = "running"
Stepwise == Questions \/ Library # {}
Over(s) == slot[s].pc \in {"gone", "refused", "ended"}
Uses(s, d, f, n) == /\ slot[s].pc \in {"stopped", "running"} /\ slot[s].digest = d
                    /\ slot[s].folder = f /\ File(slot[s].ask) = n
(* A new process may get the number of one that has ended.                      *)
FreePid(s) ==
  LET free == {t \in Slots \ {s} : slot[t].pc = "ended" /\ \A u \in Slots \ {s, t} : slot[u].pid = slot[t].pid => Over(u)} IN
  IF Ends /\ free # {} THEN slot[CHOOSE t \in free : TRUE].pid ELSE s

Begin(s, x, helper, hops) ==
  slot' = [slot EXCEPT ![s] = [Empty EXCEPT !.pc = "look", !.native = x, !.orig = x, !.ask = x,
    !.helper = helper, !.hops = hops, !.held = TRUE, !.pid = FreePid(s)]]
Stop(s, why) ==
  slot' = [slot EXCEPT ![s].pc = "refused", ![s].why = why, ![s].held = FALSE]

Launch(s) ==
  /\ s \in Runs /\ slot[s].pc = "idle" /\ place = "here" /\ seen = "here"
  /\ \E x \in Firsts : Begin(s, x, TRUE, 0)
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>

DigestOf(x) == IF IsTwin(x)
                 THEN (CHOOSE d \in Digests : x.dir = "t-" \o d) \o "s"
                 ELSE Bytes(Follow(x))
Usable(d, f, n) == cache[d][f][n].gen > 0 /\ cache[d][f][n].good /\ cache[d][f][n].ready

(* Open and hash the program, and look for its twin. A twin that is named by   *)
(* its own path needs a record that fits.                                      *)
Look(s) ==
  /\ slot[s].pc = "look"
  /\ LET x == slot[s].ask
         n == File(x) IN
     IF IsTwin(x) /\ SelfCheck /\ \E f \in Folders : Usable(CHOOSE e \in Digests : x.dir = "t-" \o e, f, n)
       THEN LET d == CHOOSE e \in Digests : x.dir = "t-" \o e IN
            slot' = [slot EXCEPT ![s].pc = "exec", ![s].digest = d,
              ![s].folder = CHOOSE f \in Folders : Usable(d, f, n)]
       ELSE LET d == DigestOf(x) IN
            slot' = [slot EXCEPT ![s].digest = d,
              ![s].folder = IF Usable(d, "own", n) /\ ~Usable(d, "main", n) THEN "own" ELSE "main",
              ![s].pc = IF Usable(d, "main", n) \/ Usable(d, "own", n) THEN "exec" ELSE "build"]
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>

(* Other bytes were put there by an earlier run, and its program may still run. *)
Put(s, f, over) ==
  LET d == slot[s].digest
      n == File(slot[s].ask)
      c == cache[d][f][n] IN
  /\ cache' = [cache EXCEPT ![d][f][n] = [gen |-> c.gen + 1, good |-> TRUE, ready |-> c.ready]]
  /\ first' = [first EXCEPT ![d] = IF @ = NoPath THEN slot[s].orig ELSE @]
  /\ slot' = [slot EXCEPT ![s].pc = "record", ![s].folder = f]
  /\ replaced' = (replaced \/ (over /\ (~c.good \/ \E t \in Slots \ {s} : Uses(t, d, f, n))))
Adopt(s, f) ==
  /\ slot' = [slot EXCEPT ![s].pc = "record", ![s].folder = f]
  /\ UNCHANGED <<cache, first, replaced>>

PublishTwin(s) ==
  /\ slot[s].pc = "build"
  /\ LET c == cache[slot[s].digest]["main"][File(slot[s].ask)]
         o == cache[slot[s].digest]["own"][File(slot[s].ask)] IN
     /\ LoserWaits /\ c.gen > 0 => c.ready
     /\ CASE c.gen = 0 -> Put(s, "main", FALSE)
          [] c.gen > 0 /\ c.good -> IF Publish = "new" THEN Adopt(s, "main") ELSE Put(s, "main", TRUE)
          [] c.gen > 0 /\ ~c.good ->
               CASE OtherBytes = "over" -> Put(s, "main", TRUE)
                 [] OtherBytes = "refuse" -> Stop(s, "other bytes") /\ UNCHANGED <<cache, first, replaced>>
                 [] OtherBytes = "aside" ->
                      CASE o.gen = 0 -> Put(s, "own", FALSE)
                        [] o.gen > 0 /\ o.good -> Adopt(s, "own")
                        [] OTHER -> Stop(s, "other bytes") /\ UNCHANGED <<cache, first, replaced>>
  /\ UNCHANGED <<world, asked, happened, wrong, mixed>>

(* The record of app is a file. Kept beside the programs, its name is          *)
(* app.sha256, and a program of that name is replaced by it.                   *)
Record(s) ==
  /\ slot[s].pc = "record"
  /\ LET d == slot[s].digest
         f == slot[s].folder
         n == File(slot[s].ask)
         hits == ~RecordsApart /\ n = "app"
         e == cache[d][f]["app.sha256"]
         done == [cache EXCEPT ![d][f][n].ready = TRUE] IN
     /\ cache' = IF hits THEN [done EXCEPT ![d][f]["app.sha256"] = [e EXCEPT !.good = e.gen = 0]] ELSE done
     /\ replaced' = (replaced \/ (hits /\ \E t \in Slots \ {s} : Uses(t, d, f, "app.sha256")))
  /\ slot' = [slot EXCEPT ![s].pc = "exec"]
  /\ UNCHANGED <<first, world, asked, happened, wrong, mixed>>

(* The run ends after the twin is in place and before its record is.           *)
StopRun(s) ==
  /\ MayStop /\ slot[s].pc = "record"
  /\ slot' = [slot EXCEPT ![s].pc = "gone", ![s].held = FALSE]
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>

Believed(s) == IF PerLaunch THEN slot[s].orig ELSE first[slot[s].digest]

(* The new image stops before its first instruction. Every string names the    *)
(* twin. The helper's image first execs the twin itself: that exec belongs to  *)
(* the launch, or it is looked up like any other.                              *)
Exec(s) ==
  /\ slot[s].pc = "exec"
  /\ LET r == slot[s]
         t == TwinPath(r.digest, r.ask.name) IN
     IF r.helper /\ ~Handoff
       THEN /\ slot' = [slot EXCEPT ![s] = [r EXCEPT !.pc = "look", !.helper = FALSE, !.ask = t, !.orig = t]]
            /\ UNCHANGED asked
       ELSE /\ slot' = [slot EXCEPT ![s] = [r EXCEPT !.pc = "stopped", !.own = t, !.loaded = t,
                         !.image = [native |-> r.native, orig |-> Believed(s), twin |-> t]]]
            \* A question of the old image goes with it. Another process's goes on.
            /\ asked' = IF asked.step = None \/ asked.pid # r.pid THEN asked
                        ELSE IF asked.asker = "self" THEN NoQuestion
                        ELSE [asked EXCEPT !.could = @ \cup {Now(r.native, place, seen)}]
  /\ UNCHANGED <<cache, first, world, happened, wrong, replaced, mixed>>

(* The helper execs something else.                                            *)
Astray(s) ==
  /\ MayFail /\ Handoff /\ slot[s].pc = "exec" /\ slot[s].helper
  /\ happened' = happened \cup {<<"helper", s>>}
  /\ IF HelperChecked THEN Stop(s, "helper") /\ UNCHANGED mixed
     ELSE /\ slot' = [slot EXCEPT ![s].pc = "stopped", ![s].own = TwinPath(slot[s].digest, slot[s].ask.name),
                                  ![s].loaded = TwinPath(slot[s].digest, slot[s].ask.name)]
          /\ mixed' = TRUE
  /\ UNCHANGED <<cache, first, world, asked, wrong, replaced>>

(* F_GETPATH on the held file: a rename is followed, and a removed file keeps  *)
(* its last name.                                                              *)
HeldName(x) ==
  IF Follow(x) # App("p") THEN Follow(x)
  ELSE IF place = "renamed" THEN Path("p", "new") ELSE App("p")

(* The loader turns the file number into a path once, when it starts.          *)
(* The entry with the exec string is the string and a name before it. Read short, *)
(* a long one does not match, and the launch is refused as if it were missing.    *)
EntryFits(o) == WholeEntry \/ ~Long(o)
Unmatched(s) ==
  /\ slot[s].pc = "stopped" /\ ~EntryFits(Believed(s)) /\ Stop(s, "entry")
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>
Restore(s) ==
  /\ slot[s].pc = "stopped" /\ EntryFits(Believed(s))
  /\ LET o == Believed(s)
         fits == Room \/ ~Long(o)
         own == IF Restores = "none" \/ ~BeforeLoader \/ ~fits THEN slot[s].own ELSE o
         loaded == IF Restores = "all" /\ BeforeLoader THEN Follow(o) ELSE slot[s].loaded IN
     /\ slot' = [slot EXCEPT ![s].pc = "running", ![s].own = own, ![s].loaded = loaded,
                             ![s].nloaded = NativeLoaded(slot[s].native),
                             ![s].known = slot[s].image, ![s].main = ~Stepwise]
     /\ mixed' = (mixed \/ (Restores = "all" /\ ~OneFile /\ place = "replaced" /\ Follow(o) = App("p")))
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced>>

(* A startup entry is missing. The run ends by name, or goes on with the twin. *)
Missing(s) ==
  /\ MayFail /\ slot[s].pc = "stopped"
  /\ happened' = happened \cup {<<"entry", s>>}
  /\ IF SaysMissing THEN Stop(s, "entry")
     ELSE slot' = [slot EXCEPT ![s].pc = "running", ![s].nloaded = NativeLoaded(slot[s].native),
                                  ![s].known = slot[s].image]
  /\ UNCHANGED <<cache, first, world, asked, wrong, replaced, mixed>>

(* The library initializers are done and main begins.                          *)
Main(s) ==
  /\ Running(s) /\ ~slot[s].main /\ slot' = [slot EXCEPT ![s].main = TRUE]
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>

Said(kind, got, natives) == wrong' = IF got \in natives THEN wrong ELSE wrong \cup {kind}
Same == UNCHANGED <<cache, first, slot, world, asked, happened, replaced, mixed>>

AskOwn(s) ==
  /\ Running(s) /\ Said("own", slot[s].own, {NativeOwn(slot[s].native)}) /\ Same
AskLoaded(s) ==
  /\ Running(s) /\ Said("loaded", slot[s].loaded, {slot[s].nloaded}) /\ Same

(* ------------- A question about a running program, step by step ------------- *)
(* The program asks about itself, or another process of the run asks. The file,  *)
(* the run's view, and the process itself can change between any two steps. An   *)
(* answer is right if it was true at some moment of the call.                    *)
(* "path": a good question. "bad": a short buffer or another file's region,      *)
(* which the kernel settles by itself.                                           *)
Ask(s) ==
  /\ Questions /\ Running(s) /\ asked.step = None
  /\ \E k \in {"path", "bad"}, who \in {"self", "other"} :
       asked' = [NoQuestion EXCEPT !.step = "entered", !.kind = k, !.target = s, !.pid = slot[s].pid,
                   !.asker = who, !.early = (who = "self" /\ ~slot[s].main),
                   !.could = {Now(slot[s].image.native, place, seen)}]
  /\ UNCHANGED <<cache, first, slot, world, happened, wrong, replaced, mixed>>
Goes == slot[asked.target].pc # "refused"
NoProcess == Path(None, "no such process")                          \* plain-fork: an ended child
Alive(t) == slot[t].image # NoImage /\ ~Over(t)
Numbered == {t \in Slots : Alive(t) /\ slot[t].pid = asked.pid}
KernelAnswers ==
  /\ asked.step = "entered" /\ Goes
  /\ IF ~KernelFirst /\ seen # "here" /\ Running(asked.target) /\ Follow(slot[asked.target].native) = App("p")
       THEN Stop(asked.target, "question") /\ asked' = NoQuestion
       ELSE /\ UNCHANGED slot
            /\ asked' = IF asked.kind = "bad" \/ Numbered = {} THEN NoQuestion
                        ELSE [asked EXCEPT !.step = "kernel", !.text = slot[CHOOSE t \in Numbered : TRUE].image.twin]
  /\ UNCHANGED <<cache, first, world, happened, wrong, replaced, mixed>>
(* The kernel named a twin. The answer is for the process that has the number now: *)
(* it may have ended or started another program since the kernel looked.           *)
Holder == IF AtReturn THEN {t \in Numbered : slot[t].known # NoImage}
          ELSE {asked.target}
Finish(got) == /\ Said("running file", got, asked.could) /\ asked' = NoQuestion
(* The file is gone. If the process has ended or started another program, the     *)
(* file may have gone after that, and nobody can tell what was true of it before. *)
Gone(record) ==
  LET t == asked.target IN
  IF SaysMoved /\ ~\E u \in Numbered : Running(u) /\ slot[u].known = record
    THEN Stop(t, "moved") /\ asked' = NoQuestion /\ UNCHANGED wrong
    ELSE Finish(NoPath) /\ UNCHANGED slot
LookUp ==
  /\ asked.step = "kernel" /\ Goes
  /\ IF KernelFrom = "kernel" \/ (asked.early /\ AnswersFrom = "main") THEN Finish(asked.text) /\ UNCHANGED slot
     ELSE IF Holder = {} THEN Finish(NoProcess) /\ UNCHANGED slot
     ELSE LET i == slot[CHOOSE t \in Holder : TRUE].known
              o == i.orig
              name == HeldName(o) IN
          IF KernelFrom = "string" THEN Finish(Follow(o)) /\ UNCHANGED slot
          ELSE IF IsTwin(o) THEN Finish(o) /\ UNCHANGED slot
          ELSE /\ UNCHANGED <<slot, wrong>>
               /\ asked' = [asked EXCEPT !.got = name, !.from = i, !.step = IF Lookup = "none" THEN "run" ELSE "named"]
  /\ UNCHANGED <<cache, first, world, happened, replaced, mixed>>
Exists(x) == CASE x = App("p") -> place \in {"here", "replaced"}
               [] x = Path("p", "new") -> place = "renamed"
               [] OTHER -> TRUE
SecondCheck ==
  /\ asked.step = "named" /\ Goes
  /\ IF IF Lookup = "file" THEN place # "removed" \/ asked.got \notin {App("p"), Path("p", "new")} ELSE Exists(asked.got) THEN asked' = [asked EXCEPT !.step = "run"] /\ UNCHANGED <<slot, wrong>> ELSE Gone(asked.from)
  /\ UNCHANGED <<cache, first, world, happened, replaced, mixed>>
RunAnswers ==
  /\ asked.step = "run" /\ Goes
  /\ IF AsksRun /\ seen = "removed" /\ asked.got = App("p") THEN Gone(asked.from) ELSE Finish(asked.got) /\ UNCHANGED slot
  /\ UNCHANGED <<cache, first, world, happened, replaced, mixed>>
(* No reply comes. The run ends by name when the supervisor calls the platform    *)
(* again after the deadline. That it does is an assumption, see README.md.        *)
NoReply ==
  /\ MayFail /\ asked.step \in {"run", "library"} /\ Goes
  /\ asked' = [asked EXCEPT !.step = "silent"] /\ happened' = happened \cup {<<"silent", asked.target>>}
  /\ UNCHANGED <<cache, first, slot, world, wrong, replaced, mixed>>
TimeUp ==
  /\ Deadline /\ asked.step = "silent"
  /\ Stop(asked.target, "no reply") /\ asked' = NoQuestion
  /\ UNCHANGED <<cache, first, world, happened, wrong, replaced, mixed>>
(* A run that ends takes its questions with it.                                   *)
RunOver ==
  /\ asked.step # None /\ ~Goes /\ asked' = NoQuestion
  /\ UNCHANGED <<cache, first, slot, world, happened, wrong, replaced, mixed>>
Later(p, v) ==
  IF asked.step = None \/ asked.kind = "library" THEN asked
  ELSE [asked EXCEPT !.could = @ \cup {Now(slot[t].image.native, p, v) : t \in Numbered}]

(* The same question when no step between matters, from a forked child.           *)
AskForked(s) ==
  /\ Running(s)
  /\ Said("forked", IF ~Inherits \/ KernelFrom = "kernel" THEN slot[s].image.twin
                    ELSE IF IsTwin(slot[s].known.orig) THEN slot[s].known.orig
                    ELSE IF Lookup # "none" /\ AsksRun THEN Now(slot[s].known.orig, place, seen)
                    ELSE Now(slot[s].native, place, seen), {Now(slot[s].native, place, seen)})
  /\ Same

(* ------------------------------ Beside the program --------------------------- *)
Found(s) ==
  LET d == slot[s].loaded.dir IN
  IF HasSibling(d) THEN d
  ELSE IF IsTwin(slot[s].loaded) /\ Beside = "links" /\ first[slot[s].digest] # NoPath
         THEN Follow(first[slot[s].digest]).dir
         ELSE None
Sibling(s) ==
  /\ Running(s) /\ s # 3 /\ slot[s].native.name = "app"
  /\ Said("sibling", Path(Found(s), "sib"), {Path(NativeSibling(slot[s].native), "sib")})
  /\ IF Found(s) # None /\ slot[3].pc = "idle"
       THEN Begin(3, Path(Found(s), "sib"), FALSE, 1)
       ELSE UNCHANGED slot
  /\ UNCHANGED <<cache, first, world, asked, happened, replaced, mixed>>

(* The loader looks at a library before main or later, and opens the host file  *)
(* itself a moment after. Umbra can ask the run at the look: a removed library    *)
(* is missing, and for a changed one the run ends by name. A name can lead there  *)
(* through a link from a system folder.                                           *)
Lib(x) == Path("library", x)
Seen(s, l) == IF Follow(slot[s].native).dir = "p" THEN l ELSE "host"
Load(s) ==
  /\ Library # {} /\ Running(s) /\ asked.step = None
  /\ \E alias \in BOOLEAN :
       asked' = [NoQuestion EXCEPT !.step = "library", !.kind = "library", !.target = s, !.pid = slot[s].pid,
                   !.asker = "self", !.early = ~slot[s].main, !.alias = alias,
                   !.could = {Lib(NativeLibrary(slot[s].native, library))}]
  /\ UNCHANGED <<cache, first, slot, world, happened, wrong, replaced, mixed>>
SaidLibrary(got) == Said("library", Lib(got), asked.could) /\ asked' = NoQuestion
LibraryAnswered ==
  /\ asked.step = "library" /\ Goes
  /\ LET s == asked.target
         asks == (AsksLoader = "always" \/ (AsksLoader = "later" /\ ~asked.early)) /\ (Resolves \/ ~asked.alias) IN
     CASE ~HasSibling(slot[s].loaded.dir) -> SaidLibrary("missing") /\ UNCHANGED slot
       [] asks /\ Seen(s, library) = "missing" -> SaidLibrary("missing") /\ UNCHANGED slot
       [] asks /\ Seen(s, library) = "changed" -> Stop(s, "library") /\ asked' = NoQuestion /\ UNCHANGED wrong
       [] OTHER -> asked' = [asked EXCEPT !.step = "opens"] /\ UNCHANGED <<slot, wrong>>
  /\ UNCHANGED <<cache, first, world, happened, replaced, mixed>>
LoaderOpens ==
  /\ asked.step = "opens" /\ Goes /\ SaidLibrary("host")
  /\ UNCHANGED <<cache, first, slot, world, happened, replaced, mixed>>

(* The program execs its own path, or the sibling while somebody asks about it. *)
SelfExec(s) ==
  /\ Running(s) /\ slot[s].hops = 0 /\ place = "here" /\ seen = "here"
  /\ asked.step = None \/ asked.asker = "other"
  /\ \E x \in {slot[s].own} \cup (IF Questions /\ HasSibling(slot[s].loaded.dir) THEN {Path(slot[s].loaded.dir, "sib")} ELSE {}) :
     slot' = [slot EXCEPT ![s] = [Empty EXCEPT
       !.pc = "look", !.native = IF x = slot[s].own THEN NativeOwn(slot[s].native) ELSE x, !.orig = x,
       !.ask = x, !.hops = 1, !.held = TRUE, !.pid = slot[s].pid,
       !.image = slot[s].image, !.known = slot[s].known]]
  /\ happened' = happened \cup {<<"moved", s>>}
  /\ UNCHANGED <<cache, first, world, asked, wrong, replaced, mixed>>

(* An exec of q/app is asked for and fails. The program goes on as it was.     *)
FailedExec(s) ==
  /\ MayFail /\ Running(s) /\ ~slot[s].failed
  /\ slot' = [slot EXCEPT ![s].failed = TRUE, ![s].orig = IF AtExec THEN @ ELSE App("q"),
                          ![s].known.orig = IF AtExec THEN @ ELSE App("q")]
  /\ UNCHANGED <<cache, first, world, asked, happened, wrong, replaced, mixed>>

ProcessEnds(s) ==
  /\ Ends /\ Running(s)
  /\ slot' = [slot EXCEPT ![s].pc = "ended", ![s].held = ~Releases]
  /\ asked' = IF asked.step # None /\ asked.target = s /\ asked.asker = "self" THEN NoQuestion
              ELSE IF asked.step # None /\ asked.pid = slot[s].pid THEN [asked EXCEPT !.could = @ \cup {NoProcess}]
              ELSE asked
  /\ happened' = happened \cup {<<"moved", s>>}
  /\ UNCHANGED <<cache, first, world, wrong, replaced, mixed>>

(* Something outside the run touches p/app. A host ends a program whose file    *)
(* changes between its exec and its loader's start (native check "early"), so   *)
(* only programs that run already can be renamed or removed. Another file under *)
(* the name is allowed at any step: it must not be mixed with the first.        *)
Open(s) == slot[s].pc # "look"
Move ==
  /\ place = "here" /\ seen = "here" /\ \A s \in Slots : Open(s)
  /\ \E s \in Slots : slot[s].pc # "idle" /\ ~Over(s)
  /\ \E how \in Outside :
       /\ how # "replaced" => \A s \in Slots : slot[s].pc \in {"idle", "running"} \/ Over(s)
       /\ place' = how /\ asked' = Later(how, seen)
  /\ UNCHANGED <<cache, first, slot, seen, library, happened, wrong, replaced, mixed>>
ChangeInRun ==
  /\ seen = "here" /\ place = "here" /\ \E s \in Slots : Running(s)
  /\ \A s \in Slots : Open(s)
  /\ \E how \in InRun : seen' = how /\ asked' = Later(place, how)
  /\ UNCHANGED <<cache, first, slot, place, library, happened, wrong, replaced, mixed>>
ChangeLibrary ==
  /\ library = "host" /\ \E s \in Slots : Running(s)
  /\ \E how \in Library :
       /\ library' = how
       /\ asked' = IF asked.kind # "library" THEN asked
                   ELSE [asked EXCEPT !.could = @ \cup {Lib(NativeLibrary(slot[asked.target].native, how))}]
  /\ UNCHANGED <<cache, first, slot, place, seen, happened, wrong, replaced, mixed>>

Next ==
  \/ \E s \in Slots :
       \/ Launch(s)
       \/ Look(s)
       \/ PublishTwin(s)
       \/ Record(s)
       \/ StopRun(s)
       \/ Exec(s)
       \/ Astray(s)
       \/ Restore(s)
       \/ Unmatched(s)
       \/ Missing(s)
       \/ Main(s)
       \/ AskOwn(s)
       \/ AskLoaded(s)
       \/ Ask(s)
       \/ AskForked(s)
       \/ Sibling(s)
       \/ Load(s)
       \/ SelfExec(s)
       \/ FailedExec(s)
       \/ ProcessEnds(s)
  \/ KernelAnswers
  \/ LookUp
  \/ SecondCheck
  \/ RunAnswers
  \/ NoReply
  \/ TimeUp
  \/ RunOver
  \/ LibraryAnswered
  \/ LoaderOpens
  \/ Move
  \/ ChangeInRun
  \/ ChangeLibrary

(* A launch that began goes on by itself, and so does a question.              *)
Steps(s) == Look(s) \/ PublishTwin(s) \/ Record(s) \/ Exec(s) \/ Restore(s) \/ Unmatched(s)
QuestionSteps == KernelAnswers \/ LookUp \/ SecondCheck \/ RunAnswers \/ TimeUp \/ RunOver \/ LibraryAnswered \/ LoaderOpens
Spec == Init /\ [][Next]_vars /\ (\A s \in Slots : WF_vars(Steps(s))) /\ WF_vars(QuestionSteps)

(* -------------------------------- Properties -------------------------------- *)
(* Every path answer is the native one, or the run ended by name instead.      *)
PathsAsNative == wrong \cap {"own", "loaded", "running file", "forked"} = {}
(* The program finds the sibling that is beside its original, and no other.    *)
SiblingAsNative == "sibling" \notin wrong
(* The program never gets a library that the run does not see.                 *)
LibraryAsNative == "library" \notin wrong
(* No twin is made from a twin.                                                *)
NoChain == \A s \in Slots : slot[s].digest \in {None, "x", "y", "z"}
(* A twin that a program runs from is never replaced.                          *)
InUseKept == ~replaced
(* A program is named after the file whose bytes it runs.                      *)
OneIdentity == ~mixed
(* A held file goes with the process that ran from it.                         *)
ReleasedAtEnd == \A s \in Slots : Over(s) => ~slot[s].held
(* A run ends by name only when its cause really occurred.                     *)
RefusedForCause == \A s \in Slots : slot[s].pc = "refused" =>
  CASE slot[s].why = "no reply" -> <<"silent", s>> \in happened
    [] slot[s].why \in {"entry", "helper", "moved"} -> <<slot[s].why, s>> \in happened
    [] slot[s].why = "library" -> library = "changed"
    [] slot[s].why = "other bytes" -> \A f \in Folders : ~cache[slot[s].digest][f]["app"].good
    [] OTHER -> FALSE
(* Every launch comes to run, or its run has ended.                            *)
Settled == \A s \in Slots : slot[s].pc = "look" ~> slot[s].pc \in {"running", "gone", "refused", "ended"}
(* Every question and every look at a library ends.                            *)
QuestionsEnd == asked.step # None ~> asked.step = None
=============================================================================
