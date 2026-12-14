# Invoked with /bin/sh -c. Paths are positional arguments, never shell source.
kind=$1
pid=$2
target=$3
work=$4
name=${work##*/}
child=
group=

# Launch Services owns the macOS process, not open(1). Match the executable
# and per-update arguments. An AppImage runtime can also fork helpers that
# don't retain those arguments, so give the launch its own process group.
replacement_pids() {
    /bin/ps -ww -x -U "$(id -u)" -o pid=,ppid=,pgid=,stat=,args= |
        /usr/bin/awk -v helper="$$" -v child="$child" -v group="$group" -v name="$name" '
            $1 == helper { seen = 1; next }
            $1 !~ /^[0-9]+$/ || $1 <= 1 || $4 ~ /^Z/ { next }
            ($1 == child && $2 == helper) || (group && $3 == group) { print $1; next }
            NF >= 7 && $(NF-2) ~ /(^|\/)postman-gpui$/ &&
                $(NF-1) == "--postman-update-startup" && $NF == name { print $1 }
            END { if (!seen) exit 1 }
        '
}

stop_replacement() {
    # Recheck ownership before escalating. If we cannot verify exit, leave
    # the backup intact. Only our direct child can be reaped with wait.
    live=$(replacement_pids) || return 1
    for signal in TERM KILL; do
        [ -n "$live" ] || break
        for process in $live; do kill -"$signal" "$process" 2>/dev/null || :; done
        for attempt in 1 2 3; do
            sleep 1
            live=$(replacement_pids) || return 1
            [ -n "$live" ] || break
        done
    done
    [ -z "$live" ] || return 1
    if [ -n "$child" ]; then wait "$child" 2>/dev/null || :; fi
}

# The replacement renames pending to ready after drawing its first window.
# Removing pending wins against a late acknowledgement if startup timed out.
wait_for_startup() {
    remaining=60
    while [ -f "$work/pending" ] && [ "$remaining" -gt 0 ]; do
        if [ -n "$child" ] && ! kill -0 "$child" 2>/dev/null; then
            # The launcher may have exited while its fork is still starting.
            live=$(replacement_pids) || break
            [ -n "$live" ] || break
        fi
        sleep 1
        remaining=$((remaining - 1))
    done
    /bin/rm -f "$work/pending" || exit 1
    if [ -f "$work/ready" ]; then return 0; fi
    stop_replacement || exit 1
    return 1
}

while kill -0 "$pid" 2>/dev/null; do sleep 1; done

case "$kind" in
    macos)
        staged=$5
        backup="$work/previous.app"
        if /bin/mv "$target" "$backup"; then
            if /bin/mv "$staged" "$target" &&
                /usr/bin/touch "$work/pending" &&
                /usr/bin/open -n "$target" --args --postman-update-startup "$name" &&
                wait_for_startup; then
                /bin/rm -rf "$work"
                exit 0
            fi
            # Keep the backup if either move fails during rollback.
            if [ -e "$target" ]; then /bin/mv "$target" "$staged" || exit 1; fi
            /bin/mv "$backup" "$target" || exit 1
        fi
        /bin/rm -rf "$work"
        /usr/bin/open -n "$target"
        /usr/bin/osascript -e 'display alert "Postman GPUI update failed" message "Open the release page to install the update manually."'
        ;;
    appimage)
        # Rust already swapped the image atomically and retained a hard link.
        if /usr/bin/touch "$work/pending"; then
            if command -v setsid >/dev/null 2>&1; then
                setsid "$target" --postman-update-startup "$name" &
                child=$!
                group=$child
            else
                "$target" --postman-update-startup "$name" &
                child=$!
            fi
            if wait_for_startup; then
                /bin/rm -rf "$work"
                exit 0
            fi
        fi
        /bin/mv -f "$work/previous.AppImage" "$target" || exit 1
        /bin/rm -rf "$work"
        "$target" &
        ;;
esac
exit 1
