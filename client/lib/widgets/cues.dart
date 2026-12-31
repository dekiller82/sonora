import 'dart:math';

import 'package:flutter/gestures.dart' show DragStartBehavior, kPrimaryButton;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show CueSetView, CueView, PlayerView, SongView;
import '../state.dart';
import '../theme.dart';
import 'common.dart';
import 'player.dart' show phoneSheet;

/// Whether the floating pads are shown on desktop.
final cuesOpen = ValueNotifier(false);

/// The DJ program whose cues are shown when a song has them from several.
final cueProgram = ValueNotifier('');

/// The queue keeps songs as they were when they were added, so look for newer cues in the library.
List<CueSetView> cueSets(SongView? s) => s == null ? const [] : (store.byKey[s.key]?.cues ?? s.cues);

CueSetView? cueSet(SongView? s) {
  final sets = cueSets(s);
  return sets.where((c) => c.from == cueProgram.value).firstOrNull ?? sets.firstOrNull;
}

List<CueView> cuesOf(SongView? s) => cueSet(s)?.cues ?? const [];

bool cueActive(PlayerView? p, CueView c) => c.endMs != null && p?.loopStartMs == c.startMs && p?.loopEndMs == c.endMs;

/// Jumps to a cue, also from a paused song. A loop repeats until it is triggered again.
void triggerCue(CueView c) {
  final p = store.player.value;
  if (cueActive(p, c)) return core.leaveLoop();
  final end = c.endMs;
  end == null ? core.seek(ms: c.startMs) : core.loopBetween(startMs: c.startMs, endMs: end);
  core.setPlaying(on_: true);
  core.prepareCues(key: p?.song?.key); // the first one may wait a moment, the next ones do not
}

const _digits = [
  [PhysicalKeyboardKey.digit1, PhysicalKeyboardKey.numpad1],
  [PhysicalKeyboardKey.digit2, PhysicalKeyboardKey.numpad2],
  [PhysicalKeyboardKey.digit3, PhysicalKeyboardKey.numpad3],
  [PhysicalKeyboardKey.digit4, PhysicalKeyboardKey.numpad4],
  [PhysicalKeyboardKey.digit5, PhysicalKeyboardKey.numpad5],
  [PhysicalKeyboardKey.digit6, PhysicalKeyboardKey.numpad6],
  [PhysicalKeyboardKey.digit7, PhysicalKeyboardKey.numpad7],
  [PhysicalKeyboardKey.digit8, PhysicalKeyboardKey.numpad8],
];

/// The keys 1 to 8, by their place on the keyboard. With Shift they are the second eight pads.
bool cueKey(KeyEvent e) {
  final i = _digits.indexWhere((k) => k.contains(e.physicalKey));
  if (i < 0 || HardwareKeyboard.instance.isAltPressed) return false;
  final slot = HardwareKeyboard.instance.isShiftPressed ? i + 8 : i;
  final c = cuesOf(store.player.value?.song).where((c) => c.slot == slot).firstOrNull;
  if (c != null) triggerCue(c);
  return c != null;
}

/// Serato counts its loops on their own, after eight cues.
String cueLabel(String from, CueView c) => from == 'Serato' && c.slot > 7 ? 'L${c.slot - 7}' : '${c.slot + 1}';

/// Dark colours, such as the blue of Serato, are made lighter so that they show on a dark page.
Color cueColor(CueView c) {
  final color = Color(0xff000000 | c.color);
  return Color.lerp(color, Colors.white, (.35 - color.computeLuminance()).clamp(0, .35))!;
}

/// Opens the pads. Only there when the song has hotcues.
class CueButton extends StatelessWidget {
  const CueButton(this.song, {super.key, this.size = 20});
  final SongView song;
  final double size;
  @override
  Widget build(BuildContext context) => cueSets(song).isEmpty
      ? const SizedBox.shrink()
      : ValueListenableBuilder(
          valueListenable: cuesOpen,
          builder: (context, on, _) => IconButton(
            iconSize: size,
            tooltip: 'Hotcues',
            onPressed: () => isPhone(context) ? phoneSheet(context, const Padding(padding: EdgeInsets.fromLTRB(16, 0, 16, 16), child: CuePads())) : cuesOpen.value = !on,
            icon: Icon(Icons.apps_rounded, color: on && !isPhone(context) ? C.accent : C.dim),
          ),
        );
}

/// One pad for each hotcue of the song that plays.
class CuePads extends StatefulWidget {
  const CuePads({super.key});
  @override
  State<CuePads> createState() => _CuePadsState();
}

class _CuePadsState extends State<CuePads> {
  String? _key;

  @override
  void initState() {
    super.initState();
    store.player.addListener(_follow);
    _follow();
  }

  @override
  void dispose() {
    store.player.removeListener(_follow);
    core.prepareCues();
    super.dispose();
  }

  void _follow() {
    final key = store.player.value?.song?.key;
    if (key != _key) core.prepareCues(key: _key = key);
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([store.player, cueProgram]),
    builder: (context, _) {
      final p = store.player.value, set = cueSet(p?.song);
      if (set == null) {
        return const Padding(padding: EdgeInsets.symmetric(vertical: 24), child: Center(child: Text('This song has no hotcues', style: TextStyle(color: C.dim))));
      }
      final sets = cueSets(p?.song);
      return Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (sets.length > 1) ...[
            Wrap(spacing: 8, children: [for (final s in sets) IntrinsicWidth(child: FilterPill(s.from, on: s.from == set.from, onTap: () => cueProgram.value = s.from))]),
            const SizedBox(height: 12),
          ],
          LayoutBuilder(
            builder: (_, box) => Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [for (final c in set.cues) SizedBox(width: ((box.maxWidth - 24) / 4).floorToDouble(), height: 72, child: _Pad(c, cueLabel(set.from, c), on: cueActive(p, c)))],
            ),
          ),
        ],
      );
    },
  );
}

class _Pad extends StatefulWidget {
  const _Pad(this.cue, this.label, {required this.on});
  final CueView cue;
  final String label;
  final bool on;
  @override
  State<_Pad> createState() => _PadState();
}

class _PadState extends State<_Pad> {
  bool _down = false;

  @override
  Widget build(BuildContext context) {
    final c = widget.cue, color = cueColor(c), loop = c.endMs != null;
    final name = c.name.isEmpty ? (loop ? 'Loop' : 'Cue') : c.name;
    return Semantics(
      button: true,
      toggled: loop ? widget.on : null,
      label: '${loop ? 'Loop' : 'Hotcue'} ${widget.label}, ${c.name.isEmpty ? '' : '${c.name}, '}${time(c.startMs)}',
      excludeSemantics: true,
      onTap: () => triggerCue(c),
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        // On the press itself, because a tap is only known when the finger is up again.
        child: Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: (e) {
            if (e.buttons != kPrimaryButton) return;
            setState(() => _down = true);
            triggerCue(c);
          },
          onPointerUp: (_) => setState(() => _down = false),
          onPointerCancel: (_) => setState(() => _down = false),
          child: AnimatedContainer(
            duration: _down ? Duration.zero : Motion.hover,
            padding: const EdgeInsets.all(8),
            decoration: BoxDecoration(
              color: Color.alphaBlend(color.withValues(alpha: _down ? .7 : (widget.on ? .5 : .22)), C.raised),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: widget.on || _down ? color : color.withValues(alpha: .5), width: widget.on ? 2 : 1),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    Container(
                      constraints: const BoxConstraints(minWidth: 20),
                      height: 18,
                      alignment: Alignment.center,
                      decoration: BoxDecoration(color: color, borderRadius: BorderRadius.circular(4)),
                      child: Text(widget.label, style: TextStyle(fontSize: 12, height: 1, fontWeight: FontWeight.w800, color: color.computeLuminance() > .35 ? Colors.black : Colors.white)),
                    ),
                    const Spacer(),
                    if (loop) const Icon(Icons.repeat_rounded, size: 14, color: C.text),
                  ],
                ),
                const Spacer(),
                Text(name, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600)),
                Text(time(c.startMs), maxLines: 1, style: const TextStyle(fontSize: 11, color: Color(0xccffffff), fontFeatures: [FontFeature.tabularFigures()])),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// The pads in a window of their own above the page. Drag it by its title.
class CueWindow extends StatefulWidget {
  const CueWindow({super.key});
  @override
  State<CueWindow> createState() => _CueWindowState();
}

/// Distance from the right and the bottom, kept while the app runs.
Offset _place = const Offset(16, Sizes.playerBar + 16);

class _CueWindowState extends State<CueWindow> {
  static const _width = 440.0;

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: cuesOpen,
    builder: (context, on, child) => on ? child! : const SizedBox.shrink(),
    child: LayoutBuilder(
      builder: (context, box) {
        final double right = _place.dx.clamp(0.0, max(0.0, box.maxWidth - _width));
        final double bottom = _place.dy.clamp(0.0, max(0.0, box.maxHeight - 200));
        return Stack(
          children: [
            Positioned(
              right: right,
              bottom: bottom,
              width: min(_width, box.maxWidth),
              child: Material(
                color: C.menu,
                elevation: 16,
                borderRadius: BorderRadius.circular(12),
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      MouseRegion(
                        cursor: SystemMouseCursors.move,
                        child: GestureDetector(
                          behavior: HitTestBehavior.opaque,
                          dragStartBehavior: DragStartBehavior.down,
                          // Several moves can come before the next frame, so only the start counts from what is shown.
                          onPanStart: (_) => _place = Offset(right, bottom),
                          onPanUpdate: (d) => setState(() => _place -= d.delta),
                          child: Row(
                            children: [
                              const Text('Hotcues', style: TextStyle(fontWeight: FontWeight.w700)),
                              const SizedBox(width: 12),
                              const Expanded(child: Text('Keys 1–8, with Shift for 9–16 or loops', maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 12, color: C.dim))),
                              IconButton(iconSize: 18, tooltip: 'Close', onPressed: () => cuesOpen.value = false, icon: const Icon(Icons.close_rounded)),
                            ],
                          ),
                        ),
                      ),
                      const CuePads(),
                    ],
                  ),
                ),
              ),
            ),
          ],
        );
      },
    ),
  );
}
