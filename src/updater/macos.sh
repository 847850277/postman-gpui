# Invoked with /bin/sh -c. Paths are positional arguments, never shell source.
pid=$1
target=$2
staged=$3
work=$4
backup="$work/previous.app"

while kill -0 "$pid" 2>/dev/null; do sleep 1; done

if /bin/mv "$target" "$backup"; then
    if /bin/mv "$staged" "$target" && /usr/bin/open "$target"; then
        /bin/rm -rf "$work"
        exit 0
    fi
    # Keep the backup if restoration fails. Never delete the original on error.
    if [ -e "$target" ]; then /bin/mv "$target" "$staged" || exit 1; fi
    /bin/mv "$backup" "$target" || exit 1
fi
/bin/rm -rf "$work"
/usr/bin/osascript -e 'display alert "Postman GPUI update failed" message "Open the release page to install the update manually."'
/usr/bin/open "$target"
exit 1
