import 'package:material_ui/material_ui.dart';

import 'widgets/common.dart';

/// A tab and the pages open on top of it.
typedef Place = ({int tab, List<Widget> pages});

/// The places visited in the main panel, for back and forward as in a browser.
///
/// Neighbours differ by one opened page, or by a change to a bare tab. So closing
/// a page always leads to the place before it.
class PageHistory extends ChangeNotifier {
  static const _start = (tab: 0, pages: <Widget>[]);
  final _past = <Place>[], _future = <Place>[];
  Place _now = _start;
  bool _moving = false;

  int get tab => _now.tab;
  bool get atRoot => _now.pages.isEmpty;
  bool get canGoBack => _past.isNotEmpty;
  bool get canGoForward => _future.isNotEmpty;

  /// For a new shell. Its navigator is empty.
  void reset() {
    _past.clear();
    _future.clear();
    _now = _start;
  }

  void open(Widget page) => _visit((tab: tab, pages: [..._now.pages, page]));

  void go(int to) {
    if (to != tab || !atRoot) _visit((tab: to, pages: const []));
  }

  void back() {
    if (!canGoBack) return;
    _future.add(_now);
    _show(_past.removeLast());
  }

  void forward() {
    if (!canGoForward) return;
    _past.add(_now);
    _show(_future.removeLast());
  }

  void _visit(Place p) {
    _past.add(_now);
    _future.clear();
    _show(p);
  }

  void _show(Place p) {
    final from = _now;
    _now = p;
    final nav = pages.currentState;
    if (nav != null) {
      _moving = true;
      nav.popUntil((r) => r is PageRoute); // menus
      final steps = p.pages.length - from.pages.length;
      if (p.tab == from.tab && steps == 1) {
        nav.push(pageRoute(p.pages.last));
      } else if (p.tab == from.tab && steps == -1) {
        nav.pop();
      } else {
        nav.popUntil((r) => r.isFirst);
        for (final page in p.pages) {
          nav.push(pageRoute(page));
        }
      }
      _moving = false;
    }
    notifyListeners();
  }

  /// A page closed itself, for example with its own back button.
  void _closed() {
    _future.add(_now);
    _now = _past.isEmpty ? _start : _past.removeLast();
    notifyListeners();
  }
}

class PageHistoryObserver extends NavigatorObserver {
  @override
  void didPop(Route<dynamic> route, Route<dynamic>? previousRoute) {
    if (route is PageRoute && !history._moving) history._closed();
  }
}

final history = PageHistory();
