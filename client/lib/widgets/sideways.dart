import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';

import '../theme.dart';

/// Makes a row that scrolls sideways usable with a mouse: it can be dragged, and arrows
/// at its ends move it. [chips] fade out at the ends, always show their arrows and follow the wheel.
/// Shelves show arrows under the pointer and leave the wheel to the page.
class Sideways extends StatefulWidget {
  const Sideways({super.key, this.chips = true, required this.builder});
  final bool chips;
  final Widget Function(ScrollController controller) builder;
  @override
  State<Sideways> createState() => _SidewaysState();
}

class _SidewaysState extends State<Sideways> {
  final _scroll = ScrollController();
  bool _left = false, _right = false, _over = false;

  @override
  void initState() {
    super.initState();
    _scroll.addListener(_update);
  }

  @override
  void dispose() {
    _scroll.dispose();
    super.dispose();
  }

  void _update() {
    if (!mounted || !_scroll.hasClients) return;
    final p = _scroll.position, left = p.pixels > p.minScrollExtent + 1, right = p.pixels < p.maxScrollExtent - 1;
    if (left != _left || right != _right) {
      setState(() {
        _left = left;
        _right = right;
      });
    }
  }

  void _wheel(PointerSignalEvent e) {
    if (e is! PointerScrollEvent || e.kind != PointerDeviceKind.mouse || e.scrollDelta.dx != 0) return;
    // At the end of the row the page gets the wheel back.
    if (e.scrollDelta.dy > 0 ? !_right : !_left) return;
    GestureBinding.instance.pointerSignalResolver.register(e, (_) => _scroll.position.pointerScroll(e.scrollDelta.dy));
  }

  void _step(int way) {
    final p = _scroll.position;
    _scroll.animateTo((p.pixels + way * p.viewportDimension * .8).clamp(p.minScrollExtent, p.maxScrollExtent), duration: const Duration(milliseconds: 300), curve: Motion.standard);
  }

  Widget _arrow(bool on, int way) {
    final size = widget.chips ? 28.0 : 40.0, show = on && (widget.chips || _over);
    return Positioned(
      left: way < 0 ? 4 : null,
      right: way > 0 ? 4 : null,
      top: 0,
      bottom: 0,
      child: IgnorePointer(
        ignoring: !show,
        child: ExcludeSemantics(
          excluding: !show,
          child: AnimatedOpacity(
            opacity: show ? 1 : 0,
            duration: Motion.hover,
            curve: Curves.easeOut,
            child: Center(
              child: Material(
                color: C.menu,
                shape: const CircleBorder(),
                elevation: 4,
                child: Tooltip(
                  message: way < 0 ? 'Scroll left' : 'Scroll right',
                  child: InkWell(
                    canRequestFocus: false,
                    customBorder: const CircleBorder(),
                    onTap: () => _step(way),
                    child: SizedBox.square(dimension: size, child: Icon(way < 0 ? Icons.chevron_left_rounded : Icons.chevron_right_rounded, color: C.text, size: size * .7)),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final touch = switch (Theme.of(context).platform) { TargetPlatform.android || TargetPlatform.iOS => true, _ => false };
    Widget row = NotificationListener<ScrollMetricsNotification>(
      onNotification: (_) {
        _update();
        return false;
      },
      child: ScrollConfiguration(
        behavior: ScrollConfiguration.of(context).copyWith(dragDevices: PointerDeviceKind.values.toSet(), scrollbars: false),
        child: widget.builder(_scroll),
      ),
    );
    if (widget.chips) row = Listener(onPointerSignal: _wheel, child: row);
    if (touch) return row;
    if (widget.chips) {
      row = ShaderMask(
        blendMode: BlendMode.dstIn,
        shaderCallback: (r) {
          final edge = (56 / r.width).clamp(0.0, .5);
          return LinearGradient(
            colors: [_left ? Colors.transparent : Colors.black, Colors.black, Colors.black, _right ? Colors.transparent : Colors.black],
            stops: [0, edge, 1 - edge, 1],
          ).createShader(r);
        },
        child: row,
      );
    }
    return MouseRegion(
      onEnter: (_) => setState(() => _over = true),
      onExit: (_) => setState(() => _over = false),
      child: Stack(children: [row, _arrow(_left, -1), _arrow(_right, 1)]),
    );
  }
}
