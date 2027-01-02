#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
//! What a program is told about its own location, and what it finds there, in a routed run.
#[path = "support/own_path.rs"]
mod own;

const ROUTED: bool = true;

#[test]
fn own_path_routed_answers() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["paths"]);
    out.has("/plain/app\n");
    out.has("image 0 is the program: header=1 kind=2 slide=1");
}

#[test]
fn own_path_routed_symlinked_answers() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "link/bin/app", &["paths"]);
    out.has("/link/bin/app\n");
    out.has("/pkg/app\n");
}

#[test]
fn own_path_routed_bundle() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "Demo.app/Contents/MacOS/app", &["paths"]);
    out.has("main bundle identifier=check.siblings.demo");
    own::parity(ROUTED, "Demo.app/Contents/MacOS/app", &["resource"]).has("resource of Demo");
    own::parity(ROUTED, "Demo.app/Contents/MacOS/app", &["library"]).has("framework of Demo");
}

#[test]
fn own_path_routed_sibling_runs() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["spawn"]).has("exit=7 signal=0");
    own::parity(ROUTED, "link/bin/app", &["spawn"]).has("exit=7 signal=0");
}

#[test]
fn own_path_routed_hardened_sibling_runs_its_own() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["hardened"]);
    out.has("hard ran with deeper");
    out.has("sib ran with last");
}

#[test]
fn own_path_routed_resource() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["resource"]).has("resource of plain");
}

#[test]
fn own_path_routed_listing() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["list"]).has("entry sib");
}

#[test]
fn own_path_routed_library_three_forms() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["library"]);
    for form in ["sib", "loader", "rpath"] {
        out.has(&format!("library answers {form} library of plain"));
    }
}

#[test]
fn own_path_routed_library_before_main() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/linked", &["linked"]).has("linked library answers");
}

#[test]
fn own_path_routed_path_before_main() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    own::parity_in(&place, "plain/earlyfull", &["none"], |l| {
        l.contains("initializer proc_pidpath")
    })
    .has("/plain/earlyfull\n");
    let out = own::parity(ROUTED, "plain/app", &["early"]);
    out.has("routed: library initializer proc_pidpath(self)=");
    out.has("routed: initializer proc_pidpath(self)=");
    out.has("/plain/early\n");
}

#[test]
fn own_path_routed_two_installs_first() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["installs"]);
    out.has("both running=1");
    out.has("resource of plain");
    out.has("resource of other");
}

#[test]
fn own_path_routed_two_installs_second() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["installs-second"]);
    out.has("both running=1");
    out.has("resource of plain");
    out.has("resource of other");
}

#[test]
fn own_path_routed_same_program_twice() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["two"]).has("both running=1");
}

#[test]
fn own_path_routed_fork() {
    if own::skipped() {
        return;
    }
    let out = own::parity(ROUTED, "plain/app", &["fork"]);
    out.has("forked proc_pidpath(self)=");
    out.has("proc_pidpath(ended child)=0 errno=3");
}

#[test]
fn own_path_routed_ended_process() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    let out = own::parity_in(&place, "plain/app", &["uncollected"], |l| {
        l.contains("collected child") || l.contains("end ")
    });
    out.has("end reported=1");
    out.has("proc_pidpath(uncollected child)=0 errno=3");
    out.has("proc_pidpath(collected child)=0 errno=3");
}

#[test]
fn own_path_routed_self_exec_twice() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    own::parity_in(&place, "plain/app", &["self"], |_| true).has("hop2 done");
    assert_eq!(place.twins("app").len(), 1);
}

#[test]
fn own_path_routed_script_sibling() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["script"]).has("/plain/tool");
    own::parity(ROUTED, "plain/app", &["shell"]).has("sib ran with from-shell");
}

#[test]
fn own_path_routed_region_of_program() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    let out = own::parity_in(&place, "plain/app", &["questions"], |l| {
        l.contains("region")
    });
    out.has("question region-name program");
    out.has("/plain/libkeep.dylib");
}

#[test]
fn own_path_routed_run_files() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "runfiles");
    out.exits(0);
    out.has("text of the run");
}

/// The program is told the original's path, so only a question from outside the run shows
/// that it runs from a signed copy.
#[test]
fn own_path_routed_running_image_from_outside() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    let app = own::program(&place, "app");
    let run = own::Waiting::supervised(&place, &app, "wait");
    let twin = place.twins("app").remove(0);
    assert_eq!(own::kernel_path(run.pid), twin.to_str().unwrap());
    own::Twin::of(&twin).kept();
    run.release().exits(0);
}

#[test]
fn own_path_routed_renamed_outside() {
    if own::skipped() {
        return;
    }
    own::outside(ROUTED, |app| {
        std::fs::rename(app, app.with_file_name("app.new")).unwrap()
    })
    .has("/app.new\n");
}

#[test]
fn own_path_routed_removed_outside() {
    if own::skipped() {
        return;
    }
    own::outside(ROUTED, |app| std::fs::remove_file(app).unwrap())
        .has("question path size=4096: -1 errno=2");
}

#[test]
fn own_path_routed_replaced_outside() {
    if own::skipped() {
        return;
    }
    own::outside(ROUTED, |app| {
        std::fs::remove_file(app).unwrap();
        std::fs::write(app, "another file").unwrap();
    })
    .has("/app\n");
}

#[test]
fn own_path_routed_removed_in_run() {
    if own::skipped() {
        return;
    }
    // The second one removes the file under its name on the data volume.
    for how in ["unlinkat", "data"] {
        let out = own::in_run(ROUTED, &format!("away-{how}"));
        out.exits(0);
        out.has("unlinkat(own file)=0");
        out.has("proc_pidpath(self)=0 errno=2");
    }
}

/// The server of these tests ends a run that makes a removed name again (#696). So the file is
/// removed by one of its names and made by the other.
#[test]
fn own_path_routed_replaced_in_run() {
    if own::skipped() {
        return;
    }
    own::replaced(ROUTED, "replaced-other");
}

#[test]
fn own_path_routed_library_unchanged() {
    if own::skipped() {
        return;
    }
    for form in ["full", "exec", "loader", "rpath", "cwd", "dots", "data"] {
        let out = own::in_run(ROUTED, &format!("lib-same-{form}"));
        out.exits(0);
        out.has("library of the host");
    }
}

#[test]
fn own_path_routed_library_changed_is_named() {
    if own::skipped() {
        return;
    }
    for form in ["full", "exec", "loader", "rpath", "dots", "data"] {
        let out = own::in_run(ROUTED, &format!("lib-changed-{form}"));
        out.has("same=1");
        out.lacks("library answers");
        let file = own::workspace_path(match form {
            "loader" => "libloader.dylib",
            "rpath" => "librpath.dylib",
            _ => "libsib.dylib",
        });
        out.refused(&match form {
            // The run changed the file under its usual name.
            "data" => format!(
                "cannot use the host's file /System/Volumes/Data{file}: the run changed it under its other name {file}"
            ),
            _ => format!("{file}: the run changed it"),
        });
    }
}

#[test]
fn own_path_routed_library_changed_before_main_is_named() {
    if own::skipped() {
        return;
    }
    for (form, file) in [
        ("full", "libabs.dylib"),
        ("exec", "libsib.dylib"),
        ("loader", "libloader.dylib"),
        ("rpath", "librpath.dylib"),
    ] {
        own::in_run(ROUTED, &format!("start-same-{form}")).has("linked library answers");
        let out = own::in_run(ROUTED, &format!("start-changed-{form}"));
        out.has("same=1");
        out.lacks("linked library answers");
        out.refused(&format!(
            "{}: the run changed it",
            own::workspace_path(file)
        ));
    }
}

#[test]
fn own_path_routed_library_removed() {
    if own::skipped() {
        return;
    }
    for form in ["full", "exec", "rpath"] {
        let out = own::in_run(ROUTED, &format!("lib-gone-{form}"));
        out.exits(0);
        out.has("=0 errno=0");
        out.has(")=NULL");
        out.lacks("library answers");
    }
}

#[test]
fn own_path_routed_library_added_is_named() {
    if own::skipped() {
        return;
    }
    for form in ["full", "exec"] {
        let out = own::in_run(ROUTED, &format!("lib-new-{form}"));
        out.lacks("library answers");
        out.refused(&format!(
            "{}: the run changed it",
            own::workspace_path("libnew.dylib")
        ));
    }
}

#[test]
fn own_path_routed_run_only_sibling_is_named() {
    if own::skipped() {
        return;
    }
    own::in_run(ROUTED, "runnew").refused(&format!(
        "cannot supervise program {}: only the run has this path",
        own::workspace_path("newsib")
    ));
    own::in_run(ROUTED, "runsib").refused(&format!(
        "cannot supervise program {}: modified in run, and Umbra can start only the program file that the host has",
        own::workspace_path("sib")
    ));
}

#[test]
fn own_path_routed_relative_refusal_names_path() {
    if own::skipped() {
        return;
    }
    own::in_run(ROUTED, "relative").refused(
        "relative exec/spawn path ./sib: Umbra cannot yet tell which folder of the run it starts from",
    );
}

#[test]
fn own_path_routed_held_file_released() {
    if own::skipped() {
        return;
    }
    // Thirty children ran from the file and have ended. One process is left.
    let place = own::Place::new(ROUTED);
    let app = own::program(&place, "app");
    let one = own::Waiting::supervised(&place, &app, "wait");
    let alone = own::open_copies(&one, &app);
    one.release().exits(0);
    let many = own::Waiting::supervised(&place, &app, "many");
    assert!(many.up.contains("ended=30"), "{}", many.up);
    let left = own::open_copies(&many, &app);
    many.release().exits(0);
    println!("routed: open copies alone={alone} after thirty children={left}");
    assert!(alone > 0);
    assert_eq!(left, alone);
}

#[test]
fn own_path_routed_caller_argument_kept() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    own::parity_in(&place, "plain/app", &["argument"], |l| {
        l.contains(" argv0=") || l.contains("waitpid")
    })
    .has("argv0=chosen-name");
}

#[test]
fn own_path_routed_bad_question_fails_as_native() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    own::parity_in(&place, "plain/app", &["questions"], |l| {
        ["size=1023", "size=0", "size=4097", "short", "bad address"]
            .iter()
            .any(|bad| l.contains(bad))
    });
}

#[test]
fn own_path_routed_long_spawn_argument() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    let out = own::parity_in(&place, "plain/app", &["long"], |l| {
        l.contains("argument of") || l.contains("waitpid")
    });
    out.has("returns 7");
}

#[test]
fn own_path_routed_image_zero() {
    if own::skipped() {
        return;
    }
    let place = own::Place::new(ROUTED);
    let out = own::parity_in(&place, "plain/app", &["paths"], |l| l.contains("image 0"));
    out.has("image 0 name=");
    out.has("image 0 is the program: header=1 kind=2 slide=1");
}

#[test]
fn own_path_routed_longest_path() {
    if own::skipped() {
        return;
    }
    for size in [1008, 1009, 1022, 1023] {
        own::parity(ROUTED, &own::spelled(size), &["where"])
            .has(&format!("own path of {size} bytes"));
    }
    own::parity(ROUTED, "plain/app", &["spelled"]).has("own path of 1023 bytes");
}

/// Names that lead to no library end a `dlopen`, not the run.
#[test]
fn own_path_routed_library_search_goes_on() {
    if own::skipped() {
        return;
    }
    own::parity(ROUTED, "plain/app", &["search"]).has("library answers sib library of plain");
    let out = own::in_run(ROUTED, "lib-search");
    out.exits(0);
    out.has("/resources)=NULL");
    out.has("library answers sib library of the host");
}

/// The name is the run's own, whatever the host's link leads to.
#[test]
fn own_path_routed_library_links() {
    if own::skipped() {
        return;
    }
    // The third is a library of the workspace, named through a link to its folder.
    for (target, file) in [
        ("folder", "folder/libsib.dylib"),
        ("alias", "libalias.dylib"),
        ("system", "libsystem.dylib"),
    ] {
        let same = own::in_run(ROUTED, &format!("lib-same-{target}"));
        same.exits(0);
        same.has(&format!("{file})=ok"));
        let gone = own::in_run(ROUTED, &format!("lib-gone-{target}"));
        gone.exits(0);
        gone.has(&format!("{file})=NULL"));
        // A routed run cannot put another file in the place of a link (#696, and a move over
        // it is refused). It can write to the file that the link leads to.
        let how = match (target, ROUTED) {
            ("folder", _) | ("system", true) => continue,
            (_, true) => "through",
            (_, false) => "changed",
        };
        let changed = own::in_run(ROUTED, &format!("lib-{how}-{target}"));
        changed.has("same=1");
        changed.lacks(&format!("{file})="));
        changed.refused(&format!(
            "{}: the run changed it",
            own::installed(&format!("link/{file}"))
        ));
    }
}

#[test]
fn own_path_routed_initializer_waits() {
    if own::skipped() {
        return;
    }
    for launched in [true, false] {
        let out = own::initializer(ROUTED, launched, true);
        out.exits(0);
        out.has("routed: initializer goes on");
        out.has("routed: app main runs");
    }
}

/// The limit on the start of a program covers its initializers, as it did before they ran
/// under the event loop. A local run never had one.
#[test]
fn own_path_routed_endless_initializer_is_named() {
    if own::skipped() {
        return;
    }
    for launched in [true, false] {
        let out = own::initializer(ROUTED, launched, false);
        out.lacks("main runs");
        out.refused(&format!(
            "{}: its library initializers did not finish within 10 seconds",
            own::installed("plain/early")
        ));
    }
}

/// The kernel's working folder of a routed run is `/`, so the loader would look for a name
/// that begins at the working folder in the wrong place, and then take a library with the
/// same last name beside the program. The run ends by name before that.
#[test]
fn own_path_routed_library_below_working_folder_is_named() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-below");
    out.lacks("libsib.dylib)=");
    out.refused(REFUSED);
    // The same call with the working folder in the place of an open one.
    let out = own::in_run(ROUTED, "loader-cwd");
    out.has("folders open=1");
    out.lacks("library opens");
    out.refused(REFUSED);
}
const REFUSED: &str = "relative library path ./libsib.dylib: Umbra cannot yet tell which folder of the run it starts from";

/// A name without a folder, and no such file in the working folder: the loader takes the
/// library beside the program.
#[test]
fn own_path_routed_library_plain_name() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-leaf");
    out.exits(0);
    out.has("library answers sib library of the host from ");
}

/// The working folder has a library with the plain name, and the program's own folder has
/// another. The loader looks in the working folder first, and that is the run's folder.
#[test]
fn own_path_routed_library_plain_name_in_working_folder() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-leafbelow");
    out.exits(0);
    out.has(&format!(
        "library answers sub library of the host from {}",
        own::workspace_path("sub/libsib.dylib")
    ));
}

/// A working folder that only the run has, without such a file.
#[test]
fn own_path_routed_library_plain_name_in_new_folder() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-leafmade");
    out.exits(0);
    out.has("library answers sib library of the host from ");
}

/// The folder that the program entered was moved, and another one has its name now.
#[test]
fn own_path_routed_library_plain_name_in_moved_folder() {
    if own::skipped() {
        return;
    }
    own::moved_folder(ROUTED);
}

/// The program entered the folder by its name on the data volume, and the run changes the
/// file under its usual name.
#[test]
fn own_path_routed_library_plain_name_on_data_volume() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-cwddata");
    out.exits(0);
    out.has("library answers sib library of the host from ");
    let out = own::in_run(ROUTED, "lib-changed-cwddata");
    out.has("chdir=0");
    out.lacks("dlopen(");
    let file = own::workspace_path("libsib.dylib");
    out.refused(&format!(
        "cannot use the host's file /System/Volumes/Data{file}: the run changed it under its other name {file}"
    ));
}

/// The run removed the file that the plain name leads to: the loader goes on to the
/// library beside the program.
#[test]
fn own_path_routed_library_plain_name_removed() {
    if own::skipped() {
        return;
    }
    own::removed_library(ROUTED);
}

/// The run added or changed the file that the plain name leads to.
#[test]
fn own_path_routed_library_plain_name_changed_is_named() {
    if own::skipped() {
        return;
    }
    for (case, file, how) in [
        ("lib-added-leaf", "resources/libsib.dylib", "added"),
        ("lib-changed-leafbelow", "sub/libsib.dylib", "changed"),
        ("lib-changed-cwd", "libsib.dylib", "changed"),
    ] {
        let out = own::in_run(ROUTED, case);
        out.has("chdir=0");
        out.lacks("dlopen(");
        out.refused(&format!(
            "cannot load library {}: the run {how} it",
            own::workspace_path(file)
        ));
    }
}

/// The loader names a library from a folder that it has open. The run is asked about the
/// file in that folder, and not about the one in the working folder.
#[test]
fn own_path_routed_library_from_open_folder() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "loader-folder");
    out.has("folders open=1");
    out.has("unchanged library opens=1");
    out.lacks("the other library opens");
    out.refused(&format!(
        "{}: the run changed it",
        own::workspace_path("libsib.dylib")
    ));
    let out = own::in_run(ROUTED, "loader-nofolder");
    out.has("unchanged library opens=1");
    out.lacks("the other library opens");
    out.refused(&format!(
        "{}: the loader names the library libsib.dylib from an open folder, and Umbra cannot tell which: ",
        own::workspace_path("app")
    ));
}

/// The host's link leads to a device, which is no library. The run changed nothing, so the
/// loader says so itself and the program goes on.
#[test]
fn own_path_routed_library_link_to_device() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-same-device");
    out.exits(0);
    out.has("libdevice.dylib)=NULL");
}

/// The run made a name that leads to a pipe.
#[test]
fn own_path_routed_library_added_pipe_is_named() {
    if own::skipped() {
        return;
    }
    let out = own::in_run(ROUTED, "lib-added-pipe");
    out.has("symlink(libadded.dylib)=0");
    out.lacks("dlopen(");
    out.refused(&format!(
        "cannot load library {}: the run changed it",
        own::workspace_path("libadded.dylib")
    ));
}

/// A change that the run made under a library's other name.
#[test]
fn own_path_routed_library_two_names() {
    if own::skipped() {
        return;
    }
    own::two_names(ROUTED);
}

/// A library that the run removed and made again has the run's bytes, whichever name is asked.
#[test]
fn own_path_routed_library_two_names_made_again() {
    if own::skipped() {
        return;
    }
    own::two_names_made_again(ROUTED);
}

/// The run removed its working folder: the loader goes on to the library beside the program.
#[test]
fn own_path_routed_library_plain_name_folder_removed() {
    if own::skipped() {
        return;
    }
    own::removed_folder(ROUTED);
}

/// The instruction after a call runs once, also after an error that Umbra puts in.
#[test]
fn own_path_routed_own_call_goes_on() {
    if own::skipped() {
        return;
    }
    own::own_calls(ROUTED);
}
