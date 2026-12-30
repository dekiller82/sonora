import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show Picture, SongView;
import '../state.dart';
import '../theme.dart';

/// Loads a cover through the core, which keeps it on disk.
class CoverImage extends ImageProvider<CoverImage> {
  const CoverImage(this.server, this.art, this.size);
  final String server;
  final String art;
  final int size;

  @override
  Future<CoverImage> obtainKey(ImageConfiguration configuration) => SynchronousFuture(this);

  @override
  ImageStreamCompleter loadImage(CoverImage key, ImageDecoderCallback decode) => OneFrameImageStreamCompleter(() async {
    try {
      final bytes = await core.artwork(server: server, art: art, size: size);
      final codec = await decode(await ui.ImmutableBuffer.fromUint8List(bytes));
      return ImageInfo(image: (await codec.getNextFrame()).image);
    } catch (_) {
      PaintingBinding.instance.imageCache.evict(key); // try again next time
      rethrow;
    }
  }(), informationCollector: () => [DiagnosticsProperty('art', art)]);

  @override
  bool operator ==(Object other) => other is CoverImage && other.art == art && other.size == size;
  @override
  int get hashCode => Object.hash(art, size);
}

/// A cover, or a plain tile with an icon when there is none.
class Cover extends StatelessWidget {
  const Cover(this.picture, {super.key, this.size, this.radius = 4, this.icon = Icons.music_note_rounded, this.round = false});
  final Picture? picture;
  final double? size;
  final double radius;
  final IconData icon;
  final bool round;

  @override
  Widget build(BuildContext context) {
    final empty = ColoredBox(
      color: C.artwork,
      child: LayoutBuilder(
        builder: (_, box) => Center(child: Icon(icon, color: C.faint, size: box.biggest.shortestSide.clamp(0, 400) * .4)),
      ),
    );
    Widget child = empty;
    final p = picture;
    if (p != null) {
      child = LayoutBuilder(
        builder: (context, box) {
          final px = box.biggest.longestSide * MediaQuery.devicePixelRatioOf(context);
          final want = [128, 320, 640, 1200].firstWhere((x) => x >= px, orElse: () => 1200);
          return Image(
            image: CoverImage(p.server, p.art, want),
            fit: BoxFit.cover,
            gaplessPlayback: true,
            width: double.infinity,
            height: double.infinity,
            excludeFromSemantics: true,
            errorBuilder: (_, _, _) => empty,
            frameBuilder: (_, child, frame, sync) =>
                sync ? child : AnimatedOpacity(opacity: frame == null ? 0 : 1, duration: Motion.pageIn, child: child),
          );
        },
      );
    }
    child = round ? ClipOval(child: child) : ClipRRect(borderRadius: BorderRadius.circular(radius), child: child);
    return size == null ? AspectRatio(aspectRatio: 1, child: child) : SizedBox.square(dimension: size, child: child);
  }
}

/// Four covers in a square for lists of songs from several albums.
class Mosaic extends StatelessWidget {
  const Mosaic(this.songs, {super.key, this.radius = 4, this.icon = Icons.queue_music_rounded});
  final Iterable<SongView> songs;
  final double radius;
  final IconData icon;
  @override
  Widget build(BuildContext context) {
    final arts = <String, Picture>{};
    for (final s in songs) {
      if (s.picture case final p?) arts[p.art] ??= p;
      if (arts.length == 4) break;
    }
    final p = arts.values.toList();
    if (p.length < 4) return Cover(p.firstOrNull, radius: radius, icon: icon);
    Widget row(int i) => Expanded(child: Row(children: [for (final x in p.sublist(i, i + 2)) Expanded(child: Cover(x, radius: 0))]));
    return ClipRRect(borderRadius: BorderRadius.circular(radius), child: AspectRatio(aspectRatio: 1, child: Column(children: [row(0), row(2)])));
  }
}

final _colors = <String, Color>{};

/// The most colourful tone of a cover, dark enough for white text on top.
Future<Color> coverColor(Picture? s) async {
  if (s == null) return C.artwork;
  final known = _colors[s.art];
  if (known != null) return known;
  try {
    final bytes = await core.artwork(server: s.server, art: s.art, size: 128);
    final codec = await ui.instantiateImageCodec(bytes, targetWidth: 24, targetHeight: 24);
    final image = (await codec.getNextFrame()).image;
    final data = (await image.toByteData())!;
    image.dispose();
    double r = 0, g = 0, b = 0, total = 0;
    for (var i = 0; i < data.lengthInBytes; i += 4) {
      final c = [data.getUint8(i), data.getUint8(i + 1), data.getUint8(i + 2)];
      final hi = c.reduce((a, b) => a > b ? a : b), lo = c.reduce((a, b) => a < b ? a : b);
      final w = 1 + (hi - lo) * (hi - lo) / 100.0;
      r += c[0] * w;
      g += c[1] * w;
      b += c[2] * w;
      total += w;
    }
    final hsl = HSLColor.fromColor(Color.fromARGB(255, r ~/ total, g ~/ total, b ~/ total));
    final color = hsl.withLightness(hsl.lightness.clamp(.18, .36)).withSaturation((hsl.saturation * 1.15).clamp(0, .8)).toColor();
    return _colors[s.art] = color;
  } catch (_) {
    return C.artwork;
  }
}

/// Rebuilds with the colour of a cover, fading from the last one.
class CoverColor extends StatefulWidget {
  const CoverColor({super.key, required this.picture, required this.builder, this.child});
  final Picture? picture;
  final Widget Function(BuildContext, Color, Widget?) builder;
  final Widget? child;
  @override
  State<CoverColor> createState() => _CoverColorState();
}

class _CoverColorState extends State<CoverColor> {
  Color _color = C.artwork;

  @override
  void initState() {
    super.initState();
    _color = _colors[widget.picture?.art] ?? C.artwork;
    _load();
  }

  @override
  void didUpdateWidget(CoverColor old) {
    super.didUpdateWidget(old);
    if (old.picture?.art != widget.picture?.art) _load();
  }

  Future<void> _load() async {
    final art = widget.picture?.art;
    final c = await coverColor(widget.picture);
    if (mounted && widget.picture?.art == art) setState(() => _color = c);
  }

  @override
  Widget build(BuildContext context) => TweenAnimationBuilder<Color?>(
    tween: ColorTween(end: _color),
    duration: Motion.coverColor,
    builder: (context, c, child) => widget.builder(context, c ?? _color, child),
    child: widget.child,
  );
}
