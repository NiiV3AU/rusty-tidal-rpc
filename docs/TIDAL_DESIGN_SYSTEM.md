# TIDAL Client Design System: Flyout UI Redesign
*(Verifiziert am echten TIDAL Desktop- & Web-Frontend via Chrome DevTools MCP auf `desktop.tidal.com` und der lokalen App-Installation)*

---

## 1. Das echte TIDAL-Frontend vs. Developer-Portal

Die Developer-Dokumentation nutzte lediglich generische Block-UI-Elemente. Durch die Analyse der lokalen Desktop-Installation (`C:\Users\niv\AppData\Local\TIDAL\app-2.47.0`) und das Live-Debugging von `desktop.tidal.com` konnten die tatsächlichen Frontend-Styles und Material-Prinzipien der TIDAL-App ausgelesen werden:

1. **Frosted Translucent Layers statt harter Graustufen:**
   TIDAL arbeitet primär mit dynamischer Transparenz auf weißer Basis über Tiefschwarz:
   * **Button-Grundfläche:** `rgba(255, 255, 255, 0.08)` (subtiler Milchglas-Effekt).
   * **Aktive Navigation / Selektion:** `rgba(255, 255, 255, 0.15)`.
   * **Sekundär-Texte (Künstler, Alben):** `rgba(255, 255, 255, 0.55)`.
   * **Inaktive Icons / Muted:** `rgba(255, 255, 255, 0.35)`.
   * **Micro-Labels & Dividers:** `rgba(255, 255, 255, 0.12)`.
2. **Oberflächen & Kontraste:**
   * **Hintergrund (Root Canvas):** `rgb(0, 0, 0)` (`#000000` Tiefschwarz).
   * **Now Playing / Player Bar:** `rgb(24, 24, 27)` (`#18181B` sattes Carbon-Anthrazit).
   * **Micro-Badges (Tags & Provider):** `rgb(20, 20, 20)` (`#141414`), Radius `4px`.
3. **Formensprache & Radien:**
   * **Aktions-Buttons & Pillen:** `1000px` (echte Pill-Form mit `9px 16px` Padding).
   * **Navigations-Elemente:** `12px`.
   * **Cards / Panels:** `8px`.
   * **Micro-Badges:** `4px`.
4. **Typografie:**
   * **Font-Family:** TIDAL nutzt im Desktop-Client die eigene Schrift `nationale` (`nationale-demibold`, `nationale-regular`). Auf Windows DirectWrite mappt dies perfekt auf `Segoe UI Variable Text` / `Segoe UI` mit präzisen Weights.

---

## 2. Direkte Übersetzung in Direct2D-Brushes (`src/ui.rs`)

| UI-Element | Bisher (`src/ui.rs` - Slate/Discord) | TIDAL Real Frontend Token | Direct2D Brush Definition |
| :--- | :--- | :--- | :--- |
| **Canvas Clear** | `rgba(17, 19, 24, 1.0)` | `#000000` / `#0C0C0E` | `target.Clear(Some(&rgba(12, 12, 14, 1.0)))` |
| **Track Info Card** | `rgba(26, 29, 36, 1.0)` | Player-Bar `#18181B` | `target.CreateSolidColorBrush(&rgba(24, 24, 27, 1.0), None)` |
| **Card Border** | `rgba(42, 47, 61, 1.0)` | Translucent White `8 %` | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)` |
| **Primary Text** | `rgba(248, 250, 252, 1.0)`| `#FFFFFF` (100 %) | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)` |
| **Secondary Text** | `rgba(148, 163, 184, 1.0)`| Translucent White `55 %` | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.55), None)` |
| **Muted Text / Dim**| `rgba(100, 116, 139, 1.0)`| Translucent White `35 %` | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.35), None)` |
| **Active Accent** | `rgba(45, 212, 191, 1.0)` | TIDAL Cyan `#00FFFF` / `#33FFEE` | `target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)` |
| **Paused Status** | `rgba(245, 158, 11, 1.0)` | Studio Amber `#FF9F40` | `target.CreateSolidColorBrush(&rgba(255, 159, 64, 1.0), None)` |
| **Badges (Provider)**| `rgba(30, 41, 59, 1.0)` | Micro-Badge `#141414` | `target.CreateSolidColorBrush(&rgba(20, 20, 20, 1.0), None)` |
| **Button / Pill Bg**| Verschiedene Slate-Werte | Frosted Pill `rgba(255,255,255,0.08)` | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.08), None)` |
| **Button Hover** | Slate Hover | Frosted Hover `rgba(255,255,255,0.15)` | `target.CreateSolidColorBrush(&rgba(255, 255, 255, 0.15), None)` |
| **Input Background** | `rgba(15, 23, 42, 1.0)` | Input Box `#141414` | `target.CreateSolidColorBrush(&rgba(20, 20, 20, 1.0), None)` |
| **Input Focus Ring**| `rgba(56, 189, 248, 1.0)` | TIDAL Cyan `#33FFEE` | `target.CreateSolidColorBrush(&rgba(51, 255, 238, 1.0), None)` |
| **Exit Button** | `rgba(63, 29, 36, 1.0)` | Close Hover `rgba(232, 17, 35, 0.9)` | `target.CreateSolidColorBrush(&rgba(232, 17, 35, 0.8), None)` |
