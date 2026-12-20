# `thinkterm cli move-tab`

Moves a tab to another place among its window's tabs, as dragging it along
the tab bar does. The tab that is active stays active.

`--index` puts it at a place counted from 0, the left-most, or from the
right-most when negative: `--index -1` puts it last. `--relative` moves it
that many places along, `-1` being one to the left; it stops at either end
rather than going round.

The tab is the one of the current pane, of the pane `--pane-id` or `--pane`
names, or the one `--tab-id` names.

## Synopsis

```console
{% include "../../examples/cmd-synopsis-wezterm-cli-move-tab--help.txt" %}
```
