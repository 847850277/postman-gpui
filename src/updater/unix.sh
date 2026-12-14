# Invoked with /bin/sh -c. Paths are positional arguments, never shell source.
kind=$1
pid=$2
target=$3
work=$4
name=${work##*/}
child=

# The replacement renames pending to ready after drawing its first window.
# Removing pending wins against a late acknowledgement if startup timed out.
wait_for_startup() {
    remaining=60
    while [ -f "$work/pending" ] && [ "$remaining" -gt 0 ]; do
        if [ -n "$child" ] && ! kill -0 "$child" 2>/dev/null; then break; fi
        sleep 1
        remaining=$((remaining - 1))
    done
    /bin/rm -f "$work/pending"
    [ -f "$work/ready" ]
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
            "$target" --postman-update-startup "$name" &
            child=$!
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
