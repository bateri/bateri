# bateri — brings a program back after a restart. Shared by the Mac's wrapper and the server's;
# `source`d by both as they are read, before `config.fish`.
#
# kablo starts a terminal again with `KABLO_RUN_FILE`, a file of its own that holds the command
# that was reported for it, one argument a line. The variable leaves the environment here, so
# nothing the shell starts sees it, and the directory the shell was started in is kept: that is
# where the command belongs.
#
# The command runs as `fish`'s init command (`__bateri_resume`, named with `-C` by whoever
# starts the shell), behind `config.fish` and before the first prompt. The events of a prompt
# and of a command are emitted around it, so it is a block with its time and status like any
# typed one, and the history does not hold it. With full job control ⌃Z stops it and `fg`
# brings it back.
#
# Not from a prompt hook, nor put on the command line by one: fish 3 does not run what a hook
# queues until a key is pressed, and a program a hook starts cannot be stopped.
if set -q KABLO_RUN_FILE
    if status is-interactive
        set -g __bateri_run_file $KABLO_RUN_FILE
        set -g __bateri_run_dir $PWD

        function __bateri_resume_status
            return $argv[1]
        end

        # ⌃C cancels the whole of what is being run, the init command too: the block it opened
        # is closed at the prompt that follows instead. Defined here so that it runs ahead of
        # the wrapper's own hook of the prompt, which opens the next block.
        function __bateri_resume_close --on-event fish_prompt
            set -l code $status
            set -q __bateri_resume_open; or return
            set -e __bateri_resume_open
            __bateri_resume_status $code
            emit fish_postexec ' bateri-resume'
        end

        function __bateri_resume --description 'bateri: bring a program back after a restart'
            functions -e __bateri_resume
            set -q __bateri_run_file; or return 0
            set -l file $__bateri_run_file
            set -l dir $__bateri_run_dir
            set -e __bateri_run_file
            set -e __bateri_run_dir
            set -l command_line
            # A line each, the empty ones too: an empty argument is an argument.
            while read -l line
                set -a command_line $line
            end <$file
            command rm -f -- $file
            test (count $command_line) -gt 0; or return 0
            builtin cd -- $dir; or return
            set -l name (string replace -r '^.*/' '' -- $command_line[1])
            # A script run by `sh` is named for the script, as it is for the person.
            if test "$name" = sh; and string match -q '*/*' -- "$command_line[2]"
                set name (string replace -r '^.*/' '' -- $command_line[2])
            end
            # The hooks of the prompt have not run yet: they do now, the person's with them.
            emit fish_prompt
            functions -q __bateri_resume_anchor; and __bateri_resume_anchor
            printf '\e[2mbateri: resuming %s\e[22m\n' (string escape -- $name)
            emit fish_preexec ' bateri-resume'
            set -g __bateri_resume_open 1
            set -l control interactive
            status is-full-job-control; and set control full
            status is-no-job-control; and set control none
            status job-control full
            # An external program of that name, never an alias, a function or a builtin; no
            # argument is read as shell text.
            command $command_line
            set -l code $status
            status job-control $control
            set -e __bateri_resume_open
            __bateri_resume_status $code
            emit fish_postexec ' bateri-resume'
            # The status of the program is what the first prompt sees, as after a typed line.
            __bateri_resume_status $code
        end
    end
    set -e KABLO_RUN_FILE
end
