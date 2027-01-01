"""Ask the original client to play one cooked widget animation, with a stopped control."""
import json
import os
import struct
import sys
from pathlib import Path

import ask  # Select the client executable before loading the reference machinery.
from ark_image import Unanswered
from cooked import package_file
from widget_animation_loader import prepare
import screen_questions


def _player(ark, owner, animation):
    at = owner + ark.layouts.field("UUserWidget", "ActiveSequencePlayers")[0]
    data, count = ark.u64(at), ark.i32(at + 8)
    players = [ark.u64(data + i * 8) for i in range(count)
               if ark.call("UUMGSequencePlayer::GetAnimation", ark.u64(data + i * 8)) == animation]
    if len(players) != 1:
        raise Unanswered(f"animation has {len(players)} active players")
    return players[0]


def _targets(ark, tree, animation, index, stage):
    """Bind cooked track names to actual stock target objects, including slots."""
    own = stage.objects[str(index)]["values"]
    scene_ref = own.get("MovieScene")
    if not isinstance(scene_ref, dict) or str(scene_ref["at"]) not in stage.objects:
        raise Unanswered("animation has no loaded MovieScene")
    scene = stage.objects[str(scene_ref["at"])]["values"]
    bound = scene.get("ObjectBindings", [])
    bindings = own.get("AnimationBindings", [])
    field = animation + ark.layouts.field("UWidgetAnimation", "AnimationBindings")[0]
    data, count = ark.u64(field), ark.i32(field + 8)
    if count != len(bindings):
        raise Unanswered("runtime and cooked animation binding counts differ")
    stride = ark.layouts.size("FWidgetAnimationBinding")
    found = []
    for i, binding in enumerate(bindings):
        target = ark.call("FWidgetAnimationBinding::FindRuntimeObject", data + i * stride, tree)
        if not target:
            raise Unanswered(f"no runtime widget or slot for binding {i}")
        cls = ark.get(target, "UObject", "Class")
        kind = ark.class_names.get(cls)
        if not kind or kind.startswith("/"):
            raise Unanswered(f"unknown native class for binding {i}")
        matches = [b for b in bound if b.get("ObjectGuid") == binding.get("AnimationGuid")]
        if len(matches) != 1:
            raise Unanswered(f"binding {i} has {len(matches)} matching scene bindings")
        for ref in matches[0].get("Tracks", []):
            if not isinstance(ref, dict) or str(ref.get("at")) not in stage.objects:
                raise Unanswered(f"binding {i} has an unavailable track")
            track = stage.objects[str(ref["at"])]["values"]
            name = track.get("PropertyPath") or track.get("PropertyName")
            if not isinstance(name, str) or not name or "." in name or "[" in name:
                raise Unanswered(f"unsupported track property path {name!r}")
            # field_of walks inherited fields without inventing a property address.
            placed = sys.modules["placed"]
            field_info = placed.field_of(ark, kind, name)
            if not field_info:
                raise Unanswered(f"no field {kind}.{name}")
            _, offset, (at, size, _, bits, decl) = field_info
            value_type = decl.split(" ", 1)[0]
            if value_type not in ("float", "double", "int", "bool", "FLinearColor", "FVector2D", "FMargin", "FWidgetTransform"):
                raise Unanswered(f"unsupported observable type {decl}")
            if bits:
                raise Unanswered(f"bit field {kind}.{name}")
            found.append({"binding": i, "widget": binding.get("WidgetName"),
                          "slot": binding.get("SlotWidgetName"), "class": kind,
                          "property": name, "address": target + offset + at, "size": size})
    if not found:
        raise Unanswered("animation has no supported property tracks")
    return found


def _values(ark, targets):
    return [{k: v for k, v in target.items() if k not in ("address", "size")} |
            {"value_le": ark.read(target["address"], target["size"]).hex()} for target in targets]


def ask_one(package, index, files_root):
    ark, owner, tree, _, animations, stage = prepare(package, package_file(package), files_root)
    if index not in animations:
        raise Unanswered(f"animation export {index} is not on the widget class")
    animation = animations[index]
    targets = _targets(ark, tree, animation, index, stage)
    before = _values(ark, targets)
    ark.call("UUserWidget::PlayAnimation", owner, animation)
    player = _player(ark, owner, animation)
    bounds = ark.read(player + ark.layouts.field("UUMGSequencePlayer", "TimeRange")[0], 16)
    upper_type, upper = bounds[8], struct.unpack_from("<f", bounds, 12)[0]
    if upper_type == 2 or not 0 < upper < 1e6:
        raise Unanswered("animation has no finite positive end")
    rows = []
    for delta in (0.0, upper / 2, upper / 2):
        ark.call("UUMGSequencePlayer::Tick", player, float(delta))
        rows.append({"delta": delta, "cursor": ark.get(player, "UUMGSequencePlayer", "TimeCursorPosition"),
                     "status": ark.get(player, "UUMGSequencePlayer", "PlayerStatus"), "targets": _values(ark, targets)})
    stopped = owner + ark.layouts.field("UUserWidget", "StoppedSequencePlayers")[0]
    finished_count = ark.i32(stopped + 8)
    ark.call("UUserWidget::PlayAnimation", owner, animation)
    player = _player(ark, owner, animation)
    ark.call("UUMGSequencePlayer::Tick", player, float(upper / 2))
    ark.call("UUserWidget::StopAnimation", owner, animation)
    stopped_values = _values(ark, targets)
    stopped_cursor = ark.get(player, "UUMGSequencePlayer", "TimeCursorPosition")
    ark.call("UUMGSequencePlayer::Tick", player, float(upper / 2))
    return {"package": package, "animation_export": index, "animation": stage.objects[str(index)]["name"],
            "upper": upper, "initial": before, "ticks": rows, "finished_players": finished_count,
            "stop": {"before_tick": stopped_values, "after_tick": _values(ark, targets),
                     "cursor_before": stopped_cursor, "cursor_after": ark.get(player, "UUMGSequencePlayer", "TimeCursorPosition"),
                     "status": ark.get(player, "UUMGSequencePlayer", "PlayerStatus")}}


if __name__ == "__main__":
    if len(sys.argv) != 3 or not os.environ.get("WIDGET_FILES_ROOT"):
        raise SystemExit("usage: WIDGET_FILES_ROOT=<screen files root> python widget_playback.py /Game/package animation_export")
    try:
        print(json.dumps(ask_one(sys.argv[1], int(sys.argv[2]), os.environ["WIDGET_FILES_ROOT"])))
    except (Unanswered, OSError, ValueError) as error:
        raise SystemExit(f"unanswered: {error}") from error
