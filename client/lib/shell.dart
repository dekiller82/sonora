import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'history.dart';
import 'layout.dart';
import 'pages/browse.dart';
import 'pages/servers.dart';
import 'pages/stats.dart';
import 'state.dart';
import 'theme.dart';
import 'widgets/common.dart';
import 'widgets/player.dart';
import 'widgets/together.dart';
import 'window_frame.dart';

/// The frame around every page: panels on wide windows, tabs on phones.
class Shell extends StatefulWidget {
  const Shell({super.key});
  @override
  State<Shell> createState() => _ShellState();
}

class _ShellState extends State<Shell> with SingleTickerProviderStateMixin {
  late final _open = AnimationController(vsync: this, duration: Motion.playerOpen, reverseDuration: Motion.playerClose);
  final _observer = PageHistoryObserver();
  int get _tab => history.tab;
  SidePanelKind? _panel = SidePanelKind.playing;
  String? _error;

  @override
  void initState() {
    super.initState();
    closePlayer = _close;
    history
      ..reset()
      ..addListener(_moved);
    onWindowBack = _back;
    onWindowForward = history.forward;
    HardwareKeyboard.instance.addHandler(_key);
    store.player.addListener(_showError);
  }

  @override
  void dispose() {
    closePlayer = null;
    history.removeListener(_moved);
    onWindowBack = onWindowForward = null;
    HardwareKeyboard.instance.removeHandler(_key);
    store.player.removeListener(_showError);
    _open.dispose();
    super.dispose();
  }

  void _moved() => setState(() {});

  void _back() => _open.value > 0 ? _close() : history.back();

  bool _key(KeyEvent e) {
    final k = HardwareKeyboard.instance;
    final mac = defaultTargetPlatform == TargetPlatform.macOS;
    if (e is KeyDownEvent && (mac ? k.isMetaPressed : k.isAltPressed) && (ModalRoute.of(context)?.isCurrent ?? true)) {
      if (e.logicalKey == (mac ? LogicalKeyboardKey.bracketLeft : LogicalKeyboardKey.arrowLeft)) {
        _back();
        return true;
      }
      if (e.logicalKey == (mac ? LogicalKeyboardKey.bracketRight : LogicalKeyboardKey.arrowRight)) {
        history.forward();
        return true;
      }
    }
    return handleKey(e, onSearch: () {
      _search();
      searchFocus.requestFocus();
    });
  }

  void _pointer(PointerDownEvent e) {
    if (e.buttons == kBackMouseButton) _back();
    if (e.buttons == kForwardMouseButton) history.forward();
  }

  void _showError() {
    final e = store.player.value?.error;
    if (e != null && e != _error) say(e);
    _error = e;
  }

  void _close() => _open.animateBack(0, duration: Motion.playerClose, curve: Motion.standard);
  void _expand() => _open.animateTo(1, duration: Motion.playerOpen, curve: Motion.standard);

  void _drag(DragUpdateDetails d) => _open.value -= d.primaryDelta! / MediaQuery.sizeOf(context).height;
  void _dragEnd(DragEndDetails d, {required bool wasOpen}) {
    final v = d.primaryVelocity ?? 0;
    final open = v.abs() > 700 ? v < 0 : (wasOpen ? _open.value > .75 : _open.value > .25);
    open ? _expand() : _close();
  }

  void _search() {
    if (_tab == 1 && history.atRoot) return;
    history.go(1);
    // The new page takes the focus when it appears, so take it back.
    WidgetsBinding.instance.addPostFrameCallback((_) => searchFocus.requestFocus());
  }

  void _togglePanel(SidePanelKind k) {
    if (MediaQuery.sizeOf(context).width < Sizes.rightPanelWidth) {
      showDialog<void>(context: context, builder: (_) => Dialog(alignment: Alignment.bottomRight, insetPadding: const EdgeInsets.fromLTRB(16, 16, 8, Sizes.playerBar + 8), clipBehavior: Clip.antiAlias, child: SizedBox(width: 340, height: 520, child: SidePanel(k))));
    } else {
      setState(() => _panel = _panel == k ? null : k);
    }
  }

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context);
    final roots = phone ? const [HomePage(), SearchPage(), LibraryView()] : const [HomePage(), SearchPage(), HomePage()];
    final nav = Navigator(
      key: pages,
      observers: [_observer],
      onGenerateRoute: (_) => PageRouteBuilder(pageBuilder: (_, _, _) => const SizedBox.shrink()),
      pages: [
        MaterialPage(
          key: const ValueKey('root'),
          child: AnimatedSwitcher(duration: Motion.hover, child: KeyedSubtree(key: ValueKey('$_tab $phone'), child: roots[_tab])),
        ),
      ],
      onDidRemovePage: (_) {},
    );
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (done, _) {
        if (done) return;
        if (_open.value > 0) {
          _close();
        } else if (pages.currentState?.canPop() ?? false) {
          pages.currentState!.pop();
        } else if (_tab != 0) {
          history.go(0);
        } else {
          SystemNavigator.pop();
        }
      },
      child: Listener(
        onPointerDown: _pointer,
        // The top bar is the title bar, so nothing has to stay clear of it.
        child: Scaffold(body: phone ? _phone(nav) : MediaQuery.removePadding(context: context, removeTop: true, child: _desktop(nav))),
      ),
    );
  }

  Widget _desktop(Widget nav) {
    final width = MediaQuery.sizeOf(context).width;
    Widget panel(Widget child) => ClipRRect(borderRadius: BorderRadius.circular(8), child: child);
    return Column(
      children: [
        _topBar(width),
        Expanded(
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: Sizes.gap),
            child: Row(
              children: [
                if (width >= 900)
                  ListenableBuilder(
                    listenable: layout,
                    builder: (_, _) {
                      final right = _panel != null && width >= Sizes.rightPanelWidth;
                      final room = (width - 420 - (right ? Sizes.sidePanel : 0)).clamp(PanelLayout.least, PanelLayout.most);
                      final now = layout.collapsed ? PanelLayout.rail : layout.library.clamp(PanelLayout.least, room);
                      return Row(
                        children: [
                          SizedBox(width: now, child: panel(LibraryView(compact: true, rail: layout.collapsed))),
                          ResizeHandle(width: now, onStart: layout.startDrag, onDrag: (w) => layout.drag(w, room), onEnd: layout.save),
                        ],
                      );
                    },
                  ),
                Expanded(child: panel(nav)),
                if (_panel != null && width >= Sizes.rightPanelWidth) ...[
                  const SizedBox(width: Sizes.gap),
                  SizedBox(width: Sizes.sidePanel, child: panel(SidePanel(_panel!))),
                ],
              ],
            ),
          ),
        ),
        DeviceStrip(onTap: () => _togglePanel(SidePanelKind.devices)),
        PlayerBar(panel: width >= Sizes.rightPanelWidth ? _panel : null, onPanel: _togglePanel),
      ],
    );
  }

  Widget _topBar(double width) {
    Widget control(Widget child) => WindowArea(WindowPart.control, child: child);
    Widget arrow(String name, IconData icon, VoidCallback? run) => control(IconButton(
      tooltip: name,
      onPressed: run,
      constraints: const BoxConstraints.tightFor(width: 40, height: 40),
      padding: EdgeInsets.zero,
      icon: Icon(icon, size: 32),
    ));
    return WindowArea(
      WindowPart.drag,
      child: SizedBox(
        height: Sizes.topBar,
        child: NavigationToolbar(
          middleSpacing: 8,
          leading: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const SizedBox(width: 16),
              const Icon(Icons.graphic_eq_rounded, color: C.accent, size: 28),
              if (width >= 900) ...const [SizedBox(width: 8), Text('Sonora', style: TextStyle(fontSize: 18, fontWeight: FontWeight.w800))],
              const SizedBox(width: 12),
              arrow('Go back', Icons.chevron_left_rounded, history.canGoBack ? _back : null),
              arrow('Go forward', Icons.chevron_right_rounded, history.canGoForward ? history.forward : null),
            ],
          ),
          middle: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              control(Pressable(
                label: 'Home',
                onTap: () => history.go(0),
                child: Container(width: 48, height: 48, decoration: const BoxDecoration(color: C.raised, shape: BoxShape.circle), child: Icon(_tab == 0 ? Icons.home_rounded : Icons.home_outlined, color: C.text)),
              )),
              const SizedBox(width: 8),
              Flexible(child: ConstrainedBox(constraints: BoxConstraints(maxWidth: (width * .4).clamp(200, 474)), child: control(SearchField(onFocus: _search)))),
            ],
          ),
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              control(IconButton(tooltip: 'Listening stats', onPressed: () => openPage(const StatsPage()), icon: const Icon(Icons.insights_rounded))),
              control(IconButton(tooltip: 'Servers and settings', onPressed: () => openPage(const ServersPage()), icon: const Icon(Icons.settings_outlined))),
              SizedBox(width: ownTitleBar ? WindowFrame.buttons + 8 : 16),
            ],
          ),
        ),
      ),
    );
  }

  Widget _phone(Widget nav) => ListenableBuilder(
    listenable: Listenable.merge([store.player, store]),
    builder: (context, nav) {
      final p = store.player.value;
      final has = p?.song != null;
      // The small player says itself which device it controls.
      final strip = togetherLine() != null || store.playingElsewhere != null || (!has && (p?.device ?? '').isNotEmpty);
      final bottom = MediaQuery.paddingOf(context).bottom;
      return Stack(
        fit: StackFit.expand,
        children: [
          Positioned.fill(bottom: Sizes.phoneBar + bottom + (has ? Sizes.miniPlayer : 0) + (strip ? DeviceStrip.phone : 0), child: MediaQuery.removePadding(context: context, removeBottom: true, child: nav!)),
          Positioned(
            left: 0,
            right: 0,
            bottom: 0,
            child: ColoredBox(
              color: C.panel,
              child: Column(
                children: [
                  if (strip) DeviceStrip(height: DeviceStrip.phone, onTap: () => phoneSheet(context, const DeviceList())),
                  if (has)
                    FadeTransition(
                      opacity: ReverseAnimation(CurvedAnimation(parent: _open, curve: const Interval(0, .3))),
                      child: MiniPlayer(p: p!, onOpen: _expand, onDrag: _drag, onDragEnd: (d) => _dragEnd(d, wasOpen: false)),
                    ),
                  SizedBox(
                    height: Sizes.phoneBar + bottom,
                    child: Padding(
                      padding: EdgeInsets.only(bottom: bottom),
                      child: Row(
                        children: [
                          for (final (i, icon, active, name) in const [(0, Icons.home_outlined, Icons.home_rounded, 'Home'), (1, Icons.search_rounded, Icons.saved_search_rounded, 'Search'), (2, Icons.library_music_outlined, Icons.library_music_rounded, 'Your Library')])
                            Expanded(
                              child: Semantics(
                                selected: _tab == i,
                                button: true,
                                child: InkResponse(
                                  onTap: () => history.go(i),
                                  child: Column(
                                    mainAxisAlignment: MainAxisAlignment.center,
                                    children: [
                                      Icon(_tab == i ? active : icon, color: _tab == i ? C.text : C.dim),
                                      const SizedBox(height: 4),
                                      Text(name, style: TextStyle(fontSize: 11, color: _tab == i ? C.text : C.dim)),
                                    ],
                                  ),
                                ),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
          if (has)
            AnimatedBuilder(
              animation: _open,
              builder: (context, child) => _open.value == 0
                  ? const SizedBox.shrink()
                  : Positioned.fill(child: FractionalTranslation(translation: Offset(0, 1 - _open.value), child: child)),
              child: FullPlayer(onClose: _close, onDrag: _drag, onDragEnd: (d) => _dragEnd(d, wasOpen: true)),
            ),
        ],
      );
    },
    child: nav,
  );
}

/// The gap beside a panel. Dragging it changes the width of the panel at its left.
class ResizeHandle extends StatefulWidget {
  const ResizeHandle({super.key, required this.width, required this.onStart, required this.onDrag, required this.onEnd});
  final double width;
  final VoidCallback onStart;
  final ValueChanged<double> onDrag;
  final VoidCallback onEnd;
  @override
  State<ResizeHandle> createState() => _ResizeHandleState();
}

class _ResizeHandleState extends State<ResizeHandle> {
  bool _over = false, _held = false;

  /// From the pointer to the width, so that the edge stays under the pointer.
  double _offset = 0;

  void _end() {
    setState(() => _held = false);
    widget.onEnd();
  }

  @override
  Widget build(BuildContext context) => MouseRegion(
    cursor: SystemMouseCursors.resizeColumn,
    onEnter: (_) => setState(() => _over = true),
    onExit: (_) => setState(() => _over = false),
    child: GestureDetector(
      behavior: HitTestBehavior.opaque,
      dragStartBehavior: DragStartBehavior.down,
      onHorizontalDragStart: (d) {
        widget.onStart();
        _offset = widget.width - d.globalPosition.dx;
        setState(() => _held = true);
      },
      onHorizontalDragUpdate: (d) => widget.onDrag(d.globalPosition.dx + _offset),
      onHorizontalDragEnd: (_) => _end(),
      onHorizontalDragCancel: () {
        if (_held) _end();
      },
      child: SizedBox(
        width: Sizes.gap,
        height: double.infinity,
        child: Center(
          child: AnimatedOpacity(
            opacity: _over || _held ? 1 : 0,
            duration: Motion.hover,
            curve: Curves.easeOut,
            child: Container(width: 1, margin: const EdgeInsets.symmetric(vertical: 8), color: _held ? C.text : C.faint),
          ),
        ),
      ),
    ),
  );
}
