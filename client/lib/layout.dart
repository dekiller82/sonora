import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

/// How wide the library is on desktop. It is kept in a small file of this device.
class PanelLayout extends ChangeNotifier {
  static const usual = 300.0, rail = 72.0, least = 240.0, most = 480.0;

  /// The width asked for. Small windows may show less of it.
  double library = usual;
  bool collapsed = false;
  File? _file;

  Future<void> open(String dir) async {
    _file = File('$dir/layout.json');
    try {
      final v = jsonDecode(await _file!.readAsString()) as Map;
      library = (v['library'] as num).toDouble().clamp(least, most);
      collapsed = v['collapsed'] as bool;
    } catch (_) {} // missing or damaged: the usual width
  }

  /// The width when the drag began. It returns after the library was dragged shut.
  double _before = usual;
  void startDrag() => _before = library;

  /// Follows a drag. Well under the least width, only the covers stay.
  void drag(double width, double room) {
    collapsed = width < (least + rail) / 2;
    library = collapsed ? _before : width.clamp(least, room);
    notifyListeners();
  }

  void toggle() {
    collapsed = !collapsed;
    notifyListeners();
    save();
  }

  Future<void> save() async {
    try {
      await _file?.writeAsString(jsonEncode({'library': library, 'collapsed': collapsed}));
    } catch (_) {} // the width is not worth an error message
  }
}

final layout = PanelLayout();
