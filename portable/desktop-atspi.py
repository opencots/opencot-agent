# SPDX-License-Identifier: MIT
"""AT-SPI access limited to one focused, XRes-verified window."""
import sys
sys.path.append('/usr/lib/python3/dist-packages')
import gi
gi.require_version('Atspi', '2.0')
from gi.repository import Atspi as A

A.init()
A.set_timeout(400, 800)


def children(obj, limit):
    return [obj.get_child_at_index(i) for i in range(min(limit, obj.get_child_count()))]


def matching(target):
    matches = []
    for app in children(A.get_desktop(0), 128):
        if not app or app.get_process_id() != target['pid']:
            continue
        for w in children(app, 64):
            if not w or w.get_name() != target['title'] or w.get_role() not in (A.Role.FRAME, A.Role.DIALOG):
                continue
            rect = w.get_component_iface().get_extents(A.CoordType.SCREEN)
            if dict(x=rect.x, y=rect.y, width=rect.width, height=rect.height) == target['bounds']:
                matches.append(w)
    if len(matches) != 1:
        raise ValueError()
    return matches[0]


def inspect_controls(target):
    if not target['focused']:
        raise ValueError()
    controls, bindings = [], []
    queue = [matching(target)]
    for obj in queue:
        if not obj or obj.get_process_id() != target['pid']:
            continue
        state = obj.get_state_set()
        role = obj.get_role()
        if role == A.Role.PASSWORD_TEXT:
            continue
        queue.extend(children(obj, 160 - len(queue)))
        if not state.contains(A.StateType.SHOWING) or not state.contains(A.StateType.VISIBLE):
            continue
        if role not in (A.Role.PUSH_BUTTON, A.Role.ENTRY, A.Role.TEXT, A.Role.LABEL):
            continue
        enabled = state.contains(A.StateType.SENSITIVE) and state.contains(A.StateType.ENABLED)
        actions = []
        value = ''
        if role == A.Role.PUSH_BUTTON:
            kind = 'button'
            iface = obj.get_action_iface()
            if enabled and iface and iface.get_n_actions() == 1:
                actions.append('invoke')
        elif role == A.Role.LABEL:
            kind = 'label'
        else:
            kind = 'text'
            if enabled and state.contains(A.StateType.EDITABLE) and obj.get_editable_text_iface():
                actions.append('set_text')
            if obj.get_text_iface():
                value = A.Text.get_text(obj, 0, 300) or ''
        controls.append(dict(ref='a'+str(len(controls)), role=kind, name=(obj.get_name() or '')[:160],
                             value=value[:300], actions=actions))
        bindings.append(obj)
        if len(controls) == 100:
            break
    if not controls:
        raise ValueError()
    return controls, bindings


def perform(target, previous, action, check):
    live = inspect_controls(target)
    if previous != live:
        raise ValueError()
    controls, bindings = live
    kind = action['action']
    for row, obj in zip(controls, bindings):
        if row['ref'] == action['target']['ref'] and kind in row['actions']:
            if kind == 'set_text':
                text = action['text']
                if not isinstance(text, str) or not 0 < len(text) <= 1000 or '\0' in text:
                    raise ValueError()
                send = obj.get_editable_text_iface().set_text_contents
                arg = text
            elif kind == 'invoke':
                send = obj.get_action_iface().do_action
                arg = 0
            else:
                raise ValueError()
            check()
            if not send(arg):
                raise RuntimeError()
            return True
    raise ValueError()
