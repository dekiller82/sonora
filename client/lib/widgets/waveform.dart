import 'dart:async';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show CueView, PlayerView;
import '../state.dart';
import '../theme.dart';
import 'common.dart';
import 'cues.dart';

final _waves = <String, Uint8List>{};

/// Seek bar that shows the loudness of the whole song. Drag or click to seek.
class WaveformSeekBar extends StatefulWidget {
  const WaveformSeekBar({super.key, this.height = 44, this.barWidth = 2, this.gap = 2, this.timesBelow = false});
  final double height;
  final double barWidth;
  final double gap;

  /// Phones show the times under the bar, and desktops beside it.
  final bool timesBelow;
  @override
  State<WaveformSeekBar> createState() => _WaveformSeekBarState();
}

class _WaveformSeekBarState extends State<WaveformSeekBar> with SingleTickerProviderStateMixin {
  Timer? _timer;
  late final AnimationController _grow = AnimationController(vsync: this, duration: Motion.waveIn);
  final _second = ValueNotifier<int>(0);

  /// How many bars are lit. Drawing happens only when this changes, which saves a lot of power.
  final _lit = ValueNotifier<int>(0);
  int _bars = 1;
  String? _key;
  Uint8List? _wave;
  double? _drag;
  List<CueView> _cues = const [];
  double? _hover;

  @override
  void initState() {
    super.initState();
    store.player.addListener(_playerChanged);
    cueProgram.addListener(_playerChanged);
    _playerChanged();
  }

  @override
  void dispose() {
    store.player.removeListener(_playerChanged);
    cueProgram.removeListener(_playerChanged);
    _timer?.cancel();
    _grow.dispose();
    _second.dispose();
    _lit.dispose();
    super.dispose();
  }

  PlayerView? get _player => store.player.value;
  int get _duration => _player?.durationMs ?? 0;

  void _playerChanged() {
    final p = _player;
    final moving = p != null && p.playing && !p.loading;
    if (moving != (_timer != null)) {
      _timer?.cancel();
      _timer = moving ? Timer.periodic(const Duration(milliseconds: 50), (_) => _update()) : null;
    }
    _update();
    if (p?.song?.key != _key) _load(p?.song?.key);
    final cues = cuesOf(p?.song);
    if (!listEquals(cues, _cues)) setState(() => _cues = cues);
  }

  void _update() {
    final at = _drag ?? (_duration == 0 ? 0.0 : store.positionNow() / _duration);
    _second.value = (at * _duration).round() ~/ 1000;
    _lit.value = (at * _bars).round();
  }

  Future<void> _load(String? key) async {
    setState(() {
      _key = key;
      _drag = null;
      _wave = _waves[key];
    });
    if (_wave != null || key == null) {
      _grow.value = 1;
      return;
    }
    _grow.value = 0;
    try {
      final w = await core.waveform(key: key);
      if (_waves.length > 200) _waves.clear();
      _waves[key] = w;
      if (!mounted || _key != key) return;
      setState(() => _wave = w);
      _grow.forward();
    } catch (_) {
      // Without a waveform this is a plain seek bar, which still works.
    }
  }

  void _seek(double to) {
    if (_duration == 0) return;
    core.seek(ms: (to.clamp(0.0, 1.0) * _duration).round());
  }

  void _step(int ms) => _seek((store.positionNow() + ms) / (_duration == 0 ? 1 : _duration));

  @override
  Widget build(BuildContext context) {
    final bar = LayoutBuilder(
      builder: (context, box) {
        double at(Offset p) => (p.dx / box.maxWidth).clamp(0.0, 1.0);
        _bars = (box.maxWidth / (widget.barWidth + widget.gap)).floor().clamp(1, 10000);
        scheduleMicrotask(() {
          if (mounted) _update();
        });
        return ValueListenableBuilder(
          valueListenable: _second,
          builder: (context, second, child) => Semantics(
            slider: true,
            label: 'Position in song',
            value: '${time(second * 1000)} of ${time(_duration)}',
            onIncrease: () => _step(10000),
            onDecrease: () => _step(-10000),
            child: child,
          ),
          child: MouseRegion(
            cursor: SystemMouseCursors.click,
            onHover: (e) => setState(() => _hover = at(e.localPosition)),
            onExit: (_) => setState(() => _hover = null),
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTapUp: (d) => _seek(at(d.localPosition)),
              onHorizontalDragStart: (d) {
                _drag = at(d.localPosition);
                _update();
              },
              onHorizontalDragUpdate: (d) {
                _drag = at(d.localPosition);
                _update();
              },
              onHorizontalDragCancel: () => _drag = null,
              onHorizontalDragEnd: (_) {
                final to = _drag;
                _drag = null;
                if (to != null) {
                  HapticFeedback.selectionClick();
                  _seek(to);
                }
              },
              child: RepaintBoundary(
                child: CustomPaint(
                  size: Size(box.maxWidth, widget.height),
                  foregroundPainter: _cues.isEmpty || _duration == 0 ? null : CuePainter(_cues, _duration),
                  painter: WaveformPainter(
                    wave: _wave,
                    lit: _lit,
                    grow: CurvedAnimation(parent: _grow, curve: Motion.enter),
                    hover: _hover,
                    barWidth: widget.barWidth,
                    gap: widget.gap,
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
    const style = TextStyle(fontSize: 12, color: C.dim, fontFeatures: [FontFeature.tabularFigures()]);
    final now = ValueListenableBuilder(
      valueListenable: _second,
      builder: (_, second, _) => Text(time(second * 1000), style: style, textAlign: TextAlign.right),
    );
    final total = Text(time(_duration), style: style);
    return ExcludeSemantics(
      excluding: _key == null,
      child: widget.timesBelow
          ? Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                bar,
                const SizedBox(height: 6),
                Row(mainAxisAlignment: MainAxisAlignment.spaceBetween, children: [now, total]),
              ],
            )
          : Row(
              children: [
                SizedBox(width: 44, child: now),
                const SizedBox(width: 8),
                Expanded(child: bar),
                const SizedBox(width: 8),
                SizedBox(width: 44, child: total),
              ],
            ),
    );
  }
}

/// The average level behind each bar, from 0 to 1, with the tallest bar at full height.
List<double> waveBars(Uint8List? wave, int n) {
  final bars = List.filled(n, 0.0);
  if (wave == null || wave.isEmpty) return bars;
  var top = 0.0;
  for (var i = 0; i < n; i++) {
    final from = i * wave.length ~/ n, to = max(from + 1, (i + 1) * wave.length ~/ n);
    var sum = 0;
    for (var k = from; k < to; k++) {
      sum += wave[k];
    }
    top = max(top, bars[i] = sum / (to - from));
  }
  if (top > 0) {
    for (var i = 0; i < n; i++) {
      bars[i] /= top;
    }
  }
  return bars;
}

class WaveformPainter extends CustomPainter {
  WaveformPainter({
    required this.wave,
    required this.lit,
    required this.grow,
    required this.hover,
    required this.barWidth,
    required this.gap,
  }) : super(repaint: Listenable.merge([lit, grow]));
  final Uint8List? wave;
  final ValueListenable<int> lit;
  final Animation<double> grow;
  final double? hover;
  final double barWidth;
  final double gap;

  @override
  void paint(Canvas canvas, Size size) {
    final step = barWidth + gap;
    final n = (size.width / step).floor();
    if (n < 1) return;
    final done = Path(), rest = Path(), between = Path();
    final h = hover == null ? null : hover! * size.width;
    final bars = waveBars(wave, n);
    for (var i = 0; i < n; i++) {
      final tall = (barWidth + (size.height - barWidth) * bars[i] * grow.value).clamp(barWidth, size.height);
      final left = i * step;
      final rect = RRect.fromLTRBR(left, (size.height - tall) / 2, left + barWidth, (size.height + tall) / 2, Radius.circular(barWidth / 2));
      final mid = left + barWidth / 2;
      // Between the playhead and the pointer, bars show what a click would skip.
      (i < lit.value ? done : (h != null && mid <= h ? between : rest)).addRRect(rect);
    }
    canvas.drawPath(rest, Paint()..color = Colors.white.withValues(alpha: .3));
    canvas.drawPath(between, Paint()..color = Colors.white.withValues(alpha: .55));
    canvas.drawPath(done, Paint()..color = hover != null ? C.accent : Colors.white);
  }

  @override
  bool shouldRepaint(WaveformPainter old) =>
      old.wave != wave || old.hover != hover || old.barWidth != barWidth || old.gap != gap || old.lit != lit;
}

/// Marks the hotcues of a song, and the length of its loops.
class CuePainter extends CustomPainter {
  CuePainter(this.cues, this.duration);
  final List<CueView> cues;
  final int duration;

  @override
  void paint(Canvas canvas, Size size) {
    for (final c in cues) {
      final x = (c.startMs / duration).clamp(0.0, 1.0) * size.width, paint = Paint()..color = cueColor(c);
      if (c.endMs case final end?) {
        final to = max(x + 2, (end / duration).clamp(0.0, 1.0) * size.width);
        canvas.drawRect(Rect.fromLTRB(x, 0, to, size.height), Paint()..color = cueColor(c).withValues(alpha: .3));
      }
      // The dark edge keeps the mark visible in front of bright bars.
      canvas.drawRect(Rect.fromLTWH(x - 2, 0, 4, size.height), Paint()..color = const Color(0x99000000));
      canvas.drawRect(Rect.fromLTWH(x - 1, 0, 2, size.height), paint);
      canvas.drawPath(Path()..addPolygon([Offset(x - 4, 0), Offset(x + 4, 0), Offset(x, 6)], true), paint);
    }
  }

  @override
  bool shouldRepaint(CuePainter old) => !listEquals(old.cues, cues) || old.duration != duration;
}
