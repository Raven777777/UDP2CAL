//! iced 界面渲染。

use crate::app::{AppState, Message, NoticeLevel, address_input_locked};
use crate::diag::LATENCY_MS;
use crate::i18n::{t, tf};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{LineHeight, Wrapping};
use iced::widget::{
    Space, button, column, container, progress_bar, row, scrollable, text, text_input,
};
use iced::{Alignment, Color, Element, Length, Task};
use std::sync::atomic::Ordering;

/// 端口输入框占位符：监听端口是编译期常量，每次重绘无需重新格式化。
static PORT_PLACEHOLDER: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| udp2cal_protocol::DEFAULT_LISTEN_PORT.to_string());

// ── 布局预算（纯常量，测试校验总高 ≤ 客户区）──
// 窗口固定 320×290：内容区 292×262。所有高度都由这里的字号/间距推导，
// 提示区固定预留 2 行（超出时在区域内滚动），因此任何提示都不会把底部状态行挤出窗口。
pub(crate) const WINDOW_WIDTH: f32 = 320.0;
pub(crate) const WINDOW_HEIGHT: f32 = 290.0;
pub(crate) const PAGE_PADDING: f32 = 14.0;
pub(crate) const CONTENT_WIDTH: f32 = WINDOW_WIDTH - PAGE_PADDING * 2.0;
pub(crate) const CONTENT_HEIGHT: f32 = WINDOW_HEIGHT - PAGE_PADDING * 2.0;

// 字号/间距按保守字体宽度上界（见 `estimate_char_width`）收紧：
// 顶行最坏三语组合（含大写宽字母与 CJK）与底栏完整文案必须仍能放进 292px，
// 不触发省略号；窗口 320×290 与 2 行提示区预算保持不变。
const LINE_HEIGHT_FACTOR: f32 = 1.3;

const TAGLINE_SIZE: f32 = 16.0;
const STATUS_SIZE: f32 = 9.0;
const TOP_ROW_GAP: f32 = 3.0;
const TOP_ROW_HEIGHT: f32 = 24.0;

const CARD_PADDING: f32 = 8.0;
const ADDRESS_LABEL_SIZE: f32 = 14.0;
const ADDRESS_LABEL_GAP: f32 = 3.0;
const ADDRESS_FIELD_HEIGHT: f32 = 32.0;
const ADDRESS_CARD_HEIGHT: f32 = CARD_PADDING * 2.0
    + ADDRESS_LABEL_SIZE * LINE_HEIGHT_FACTOR
    + ADDRESS_LABEL_GAP
    + ADDRESS_FIELD_HEIGHT;

const STATS_LABEL_SIZE: f32 = 12.0;
const STATS_VALUE_GAP: f32 = 2.0;
const STATS_VALUE_SIZE: f32 = 22.0;
const STATS_BAR_GAP: f32 = 5.0;
const STATS_BAR_HEIGHT: f32 = 3.0;
const STATS_CARD_HEIGHT: f32 = CARD_PADDING * 2.0
    + STATS_LABEL_SIZE * LINE_HEIGHT_FACTOR
    + STATS_VALUE_GAP
    + STATS_VALUE_SIZE * LINE_HEIGHT_FACTOR
    + STATS_BAR_GAP
    + STATS_BAR_HEIGHT;

const BUTTON_HEIGHT: f32 = 34.0;
const BUTTON_FONT_SIZE: f32 = 15.0;
const BUTTON_GAP: f32 = 8.0;
#[cfg(test)]
const BUTTON_COUNT: f32 = 3.0;
const BUTTON_PADDING_X: f32 = 6.0;
#[cfg(test)]
const BUTTON_TEXT_WIDTH: f32 =
    (CONTENT_WIDTH - BUTTON_GAP * (BUTTON_COUNT - 1.0)) / BUTTON_COUNT - BUTTON_PADDING_X * 2.0;

const NOTICE_FONT_SIZE: f32 = 10.0;
const NOTICE_MAX_LINES: f32 = 2.0;
const NOTICE_HEIGHT: f32 = NOTICE_FONT_SIZE * LINE_HEIGHT_FACTOR * NOTICE_MAX_LINES;
/// 提示区滚动条（内嵌）宽度与与文字之间的间距：iced 通过 `Scrollbar::spacing`
/// 将其纳入布局，文字可用宽度为 `CONTENT_WIDTH - width - spacing`，不会再被
/// 浮动滚动条遮住最右 10px（10px 字号下 CJK 可能整字不可见）。
const NOTICE_SCROLLBAR_WIDTH: f32 = 4.0;
const NOTICE_SCROLLBAR_SPACING: f32 = 4.0;
const NOTICE_TEXT_WIDTH: f32 = CONTENT_WIDTH - NOTICE_SCROLLBAR_WIDTH - NOTICE_SCROLLBAR_SPACING;

/// 底栏英文“广播地址 + Discoverable”组合在保守宽度上界下 9px 约 296px，
/// 超出 292px 预算；收紧到 8.8px 后完整保留且不触发省略（实际 YaHei 字体
/// 宽度远小于保守估算，视觉仍有富余）。
const FOOTER_FONT_SIZE: f32 = 8.8;
const FOOTER_HEIGHT: f32 = FOOTER_FONT_SIZE * LINE_HEIGHT_FACTOR;

const SECTION_GAP: f32 = 5.0;
const BUTTONS_TO_NOTICE_GAP: f32 = 4.0;
const NOTICE_TO_FOOTER_GAP: f32 = 4.0;
const CARD_INNER_WIDTH: f32 = CONTENT_WIDTH - CARD_PADDING * 2.0;

const LAYOUT_TOTAL_HEIGHT: f32 = TOP_ROW_HEIGHT
    + SECTION_GAP
    + ADDRESS_CARD_HEIGHT
    + SECTION_GAP
    + STATS_CARD_HEIGHT
    + SECTION_GAP
    + BUTTON_HEIGHT
    + BUTTONS_TO_NOTICE_GAP
    + NOTICE_HEIGHT
    + NOTICE_TO_FOOTER_GAP
    + FOOTER_HEIGHT;

/// 文本输入框样式：除边框颜色外与默认暗色主题一致。
fn input_style(
    border: Color,
) -> impl Fn(&iced::theme::Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let base = text_input::default(&iced::theme::Theme::Dark, status);
        text_input::Style {
            background: iced::Background::Color(Color::from_rgb(0.18, 0.18, 0.22)),
            border: iced::Border {
                radius: 5.0.into(),
                color: border,
                width: 1.0,
            },
            ..base
        }
    }
}

/// 卡片容器样式：背景 + 1px 圆角边框。
fn card_style(
    background: Color,
    border: Color,
) -> impl Fn(&iced::theme::Theme) -> container::Style {
    move |_| container::Style {
        background: Some(iced::Background::Color(background)),
        border: iced::Border {
            radius: 8.0.into(),
            color: border,
            width: 1.0,
        },
        ..Default::default()
    }
}

impl AppState {
    pub(crate) fn view(&self) -> Element<'_, Message> {
        let (layout_total, content_height) = (LAYOUT_TOTAL_HEIGHT, CONTENT_HEIGHT);
        debug_assert!(
            layout_total <= content_height + 0.01,
            "布局总高 {} 超出客户区 {}",
            layout_total,
            content_height
        );
        let bg = Color::from_rgb(0.08, 0.08, 0.10);
        let card_bg = Color::from_rgb(0.13, 0.13, 0.16);
        let border_color = Color::from_rgb(0.20, 0.20, 0.25);
        let accent = Color::from_rgb(0.0, 0.80, 0.45);
        let red = Color::from_rgb(0.95, 0.25, 0.30);
        let grey = Color::from_rgb(0.40, 0.40, 0.45);
        let dim = Color::from_rgb(0.55, 0.55, 0.60);

        let (sc, st) = if !self.is_running {
            (grey, t("status.stopped"))
        } else if self.connected {
            (accent, t("status.connected"))
        } else {
            (
                red,
                if self.disconnected {
                    t("status.disconnected")
                } else {
                    t("status.waiting")
                },
            )
        };

        // P2P 状态: TYPE_CONNECT 独占绑定 / 空闲
        // 已占用后不再拼接设备识别码：对用户没有意义，还会把顶部一行挤满。
        let p2p = self.session.p2p();
        let (p2p_state, p2p_color) = if !self.is_running {
            (String::new(), dim)
        } else if p2p.is_busy() {
            (t("status.p2p_busy"), Color::from_rgb(0.95, 0.55, 0.15))
        } else {
            (t("status.p2p_idle"), accent)
        };

        let vb_str = if self.vb_cable_installed {
            t("status.vb_cable")
        } else {
            t("status.vb_cable_missing")
        };
        let vb_color = if self.vb_cable_installed {
            Color::from_rgb(0.25, 0.80, 0.40)
        } else {
            Color::from_rgb(0.90, 0.55, 0.15)
        };

        // ── 底部状态行（永远只占一行，三种状态互斥）──
        //   未启动        → 广播地址
        //   已启动未连上  → 广播地址 + 可发现状态（单播应答发现服务）
        //   已连接        → 音频诊断 + 反向串流状态（地址与发现状态对用户已无意义）
        let footer_left = if self.connected {
            let s = self.session.audio_stats().snapshot();
            // 延迟放在最前：它是用户唯一能直接感知的指标，
            // 重采样计数已失去诊断价值（比率每帧都在动），只在日志里保留
            tf(
                "footer.latency",
                &[
                    ("ms", &LATENCY_MS.load(Ordering::Relaxed)),
                    ("dropped", &short_num(s.dropped)),
                    ("underrun", &short_num(s.underrun)),
                ],
            )
        } else {
            // 文案依赖当前语言：由 AppState 在构造与切换语言时生成缓存，
            // 避免每帧重绘都查表 + 格式化。
            self.footer_broadcast.clone()
        };
        let (footer_right, footer_right_color) = if !self.is_running {
            (String::new(), dim)
        } else if self.connected {
            if self.reverse_enabled {
                (t("footer.reverse_on"), Color::from_rgb(0.25, 0.80, 0.40))
            } else {
                (t("footer.reverse_off"), dim)
            }
        } else {
            // 现行发现由常驻监听线程按请求单播应答：运行且 P2P 空闲时
            // 手机端可发现本机（不再有周期广播状态机）。
            let discoverable = self.session.running() && !p2p.is_busy();
            if discoverable {
                (t("footer.discoverable"), accent)
            } else {
                (t("footer.muted"), dim)
            }
        };

        let (footer_left, footer_right) =
            fit_footer(&footer_left, &footer_right, CONTENT_WIDTH, FOOTER_FONT_SIZE);

        let mk = |label: String, color: Color, msg: Option<Message>| {
            button(text(label).size(BUTTON_FONT_SIZE).wrapping(Wrapping::None))
                .on_press_maybe(msg)
                .width(Length::Fill)
                .height(BUTTON_HEIGHT)
                .padding([5.0, BUTTON_PADDING_X])
                .style(move |_, status| {
                    let mut bg_color = color;
                    match status {
                        iced::widget::button::Status::Hovered => {
                            bg_color = Color::from_rgb(
                                (color.r + 0.06).min(1.0),
                                (color.g + 0.06).min(1.0),
                                (color.b + 0.06).min(1.0),
                            );
                        }
                        iced::widget::button::Status::Pressed => {
                            bg_color = Color::from_rgb(
                                (color.r - 0.06).max(0.0),
                                (color.g - 0.06).max(0.0),
                                (color.b - 0.06).max(0.0),
                            );
                        }
                        _ => {}
                    }
                    iced::widget::button::Style {
                        background: Some(iced::Background::Color(bg_color)),
                        text_color: Color::WHITE,
                        border: iced::Border {
                            radius: 6.0.into(),
                            ..Default::default()
                        },
                        shadow: Default::default(),
                        snap: true,
                    }
                })
        };

        let pending = self.pending_start.is_some();
        let start_c = if self.is_running {
            red
        } else if pending {
            grey
        } else {
            accent
        };
        let auto_c = if self.config.is_auto_start() {
            accent
        } else {
            grey
        };

        let db = self.last_level_db.clamp(-60.0, 0.0);
        let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);

        // 提示区：固定预留 2 行高度（NOTICE_HEIGHT），任何长错误都在区域内
        // 滚动，绝不会把底部状态行挤出客户区。文案在渲染时按当前语言取词。
        // pending 的应用状态从 `pending_start` 派生，不占通用 notice 槽；
        // 若 pending 期间出现局部 Error（如自启保存失败），优先显示该错误，
        // 但 Start 按钮仍按 pending 禁用并显示应用状态（除非 Error 覆盖）。
        let notice_view: Option<(String, NoticeLevel)> = if pending {
            match self
                .notice
                .as_ref()
                .filter(|notice| notice.level() == NoticeLevel::Error)
            {
                Some(notice) => Some((notice.render(), notice.level())),
                None => Some((t("notice.applying_firewall"), NoticeLevel::Info)),
            }
        } else {
            self.active_notice()
                .map(|notice| (notice.render(), notice.level()))
        };
        let notice_block: Element<'_, Message> = if let Some((content, level)) = notice_view {
            let color = if level == NoticeLevel::Error {
                red
            } else {
                Color::from_rgb(0.62, 0.70, 0.78)
            };
            // 内嵌滚动条由 iced 纳入布局（width + spacing），文字宽度固定为
            // 扣除滚动条后的可用宽度，最右字符不会被滚动条遮挡。
            scrollable(
                text(content)
                    .size(NOTICE_FONT_SIZE)
                    .line_height(LineHeight::Relative(LINE_HEIGHT_FACTOR))
                    .wrapping(Wrapping::WordOrGlyph)
                    .color(color)
                    .width(Length::Fixed(NOTICE_TEXT_WIDTH)),
            )
            .direction(Direction::Vertical(
                Scrollbar::new()
                    .width(NOTICE_SCROLLBAR_WIDTH)
                    .scroller_width(NOTICE_SCROLLBAR_WIDTH)
                    .spacing(NOTICE_SCROLLBAR_SPACING),
            ))
            .width(Length::Fill)
            .height(Length::Fixed(NOTICE_HEIGHT))
            .into()
        } else {
            Space::new().height(NOTICE_HEIGHT).into()
        };

        // 顶行：文本全部禁止折行并做宽度预算（三语均不溢出、不推高行高）。
        let tagline = t("app.tagline");
        let status_texts = [st, vb_str, p2p_state];
        let (tagline_fit, status_fit) = fit_top_row(
            &tagline,
            &[
                status_texts[0].as_str(),
                status_texts[1].as_str(),
                status_texts[2].as_str(),
            ],
            CONTENT_WIDTH,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );

        let base = container(
            column![
                container(
                    row![
                        text(tagline_fit)
                            .size(TAGLINE_SIZE)
                            .wrapping(Wrapping::None),
                        Space::new().width(Length::Fill),
                        text(status_fit[0].clone())
                            .color(sc)
                            .size(STATUS_SIZE)
                            .wrapping(Wrapping::None),
                        Space::new().width(TOP_ROW_GAP),
                        text(status_fit[1].clone())
                            .size(STATUS_SIZE)
                            .color(vb_color)
                            .wrapping(Wrapping::None),
                        Space::new().width(TOP_ROW_GAP),
                        text(status_fit[2].clone())
                            .size(STATUS_SIZE)
                            .color(p2p_color)
                            .wrapping(Wrapping::None),
                    ]
                    .align_y(Alignment::Center),
                )
                .height(Length::Fixed(TOP_ROW_HEIGHT))
                .width(Length::Fill)
                .clip(true),
                Space::new().height(SECTION_GAP),
                container(column![
                    text(if self.is_running {
                        t("ui.listen_port")
                    } else {
                        t("ui.target_address")
                    })
                    .size(ADDRESS_LABEL_SIZE)
                    .color(dim),
                    Space::new().height(ADDRESS_LABEL_GAP),
                    if self.is_running {
                        let addr = fit_listen_addr(
                            &self.config.listen_ip,
                            self.config.listen_port,
                            CARD_INNER_WIDTH,
                            ADDRESS_LABEL_SIZE,
                        );
                        row![
                            text(addr)
                                .size(ADDRESS_LABEL_SIZE)
                                .color(Color::WHITE)
                                .wrapping(Wrapping::None)
                        ]
                        .height(ADDRESS_FIELD_HEIGHT)
                        .align_y(Alignment::Center)
                    } else {
                        // 与运行态分支的 .height(32) 对齐：
                        // text_input 的固有高度 = 字号16 × 行高1.3 + padding(5+5) = 30.8px，
                        // 不锁高的话启停切换时这张卡片会有 1.2px 的高度跳变，把下面整列推开。
                        // pending 期间禁用输入：启动任务携带点击时的地址/端口，
                        // 完成后统一回写，避免中途编辑与结果互相覆盖。
                        let locked = address_input_locked(pending);
                        let ip_input_msg = if locked {
                            None
                        } else {
                            Some(Message::IpChanged)
                        };
                        let port_input_msg = if locked {
                            None
                        } else {
                            Some(Message::PortChanged)
                        };
                        row![
                            text_input("0.0.0.0", &self.ip_input)
                                .on_input_maybe(ip_input_msg)
                                .width(148)
                                .padding([5, 8])
                                .style(input_style(Color::from_rgb(0.25, 0.25, 0.30))),
                            text(" : ").size(16).color(dim),
                            text_input(PORT_PLACEHOLDER.as_str(), &self.port_input)
                                .on_input_maybe(port_input_msg)
                                .width(68)
                                .padding([5, 8])
                                .style(input_style(if self.port_valid {
                                    Color::from_rgb(0.25, 0.25, 0.30)
                                } else {
                                    red
                                })),
                        ]
                        .height(ADDRESS_FIELD_HEIGHT)
                        .align_y(Alignment::Center)
                    },
                ])
                .padding(CARD_PADDING)
                .width(Length::Fill)
                .style(card_style(card_bg, border_color)),
                Space::new().height(SECTION_GAP),
                container(column![
                    row![
                        column![
                            text(t("ui.bitrate")).size(STATS_LABEL_SIZE).color(dim),
                            Space::new().height(STATS_VALUE_GAP),
                            row![
                                text(format!("{:.0}", self.last_bitrate as u32))
                                    .size(STATS_VALUE_SIZE),
                                Space::new().width(3),
                                text(t("unit.kbps")).size(11).color(dim)
                            ]
                            .align_y(Alignment::End)
                        ]
                        .width(Length::FillPortion(1)),
                        column![
                            text(t("ui.level")).size(STATS_LABEL_SIZE).color(dim),
                            Space::new().height(STATS_VALUE_GAP),
                            row![
                                text(format!("{:.0}", self.last_level_db as i32))
                                    .size(STATS_VALUE_SIZE),
                                Space::new().width(3),
                                text(t("unit.db")).size(11).color(dim)
                            ]
                            .align_y(Alignment::End)
                        ]
                        .width(Length::FillPortion(1)),
                    ],
                    Space::new().height(STATS_BAR_GAP),
                    progress_bar(0.0..=1.0, frac)
                        .girth(STATS_BAR_HEIGHT)
                        .style(move |_| {
                            let bar_color = if db > -10.0 {
                                red
                            } else if db > -25.0 {
                                Color::from_rgb(0.90, 0.55, 0.15)
                            } else {
                                accent
                            };
                            iced::widget::progress_bar::Style {
                                background: iced::Background::Color(Color::from_rgb(
                                    0.18, 0.18, 0.22,
                                )),
                                bar: iced::Background::Color(bar_color),
                                border: iced::Border {
                                    radius: 2.0.into(),
                                    ..Default::default()
                                },
                            }
                        }),
                ])
                .padding(CARD_PADDING)
                .width(Length::Fill)
                .style(card_style(card_bg, border_color)),
                Space::new().height(SECTION_GAP),
                row![
                    mk(
                        if self.is_running {
                            t("ui.stop")
                        } else {
                            t("ui.start")
                        },
                        start_c,
                        if pending {
                            None
                        } else {
                            Some(Message::ToggleRunning)
                        },
                    )
                    .width(Length::FillPortion(1)),
                    Space::new().width(BUTTON_GAP),
                    mk(
                        t("ui.auto_start"),
                        auto_c,
                        Some(Message::ToggleAutoStart(!self.config.is_auto_start())),
                    )
                    .width(Length::FillPortion(1)),
                    Space::new().width(BUTTON_GAP),
                    if self.is_running {
                        let rev_on = self.reverse_enabled;
                        button(
                            text(if rev_on {
                                t("ui.reverse_stream")
                            } else {
                                t("ui.not_enabled")
                            })
                            .size(BUTTON_FONT_SIZE)
                            .wrapping(Wrapping::None),
                        )
                        .width(Length::FillPortion(1))
                        .height(BUTTON_HEIGHT)
                        .padding([5.0, BUTTON_PADDING_X])
                        .style(move |_, _| iced::widget::button::Style {
                            background: Some(iced::Background::Color(if rev_on {
                                Color::from_rgb(0.05, 0.40, 0.25)
                            } else {
                                Color::from_rgb(0.15, 0.15, 0.18)
                            })),
                            text_color: if rev_on { accent } else { dim },
                            border: iced::Border {
                                radius: 6.0.into(),
                                ..Default::default()
                            },
                            shadow: Default::default(),
                            snap: true,
                        })
                    } else {
                        mk(
                            t("ui.reverse_stream"),
                            if self.reverse_enabled { accent } else { grey },
                            Some(Message::ToggleReverse(!self.reverse_enabled)),
                        )
                    },
                ],
                Space::new().height(BUTTONS_TO_NOTICE_GAP),
                // ── 提示行：只承载错误与警告（连接状态由顶部状态点负责）──
                notice_block,
                Space::new().height(NOTICE_TO_FOOTER_GAP),
                // ── 底部状态行：单行，按连接状态切换内容 ──
                row![
                    text(footer_left)
                        .size(FOOTER_FONT_SIZE)
                        .color(grey)
                        .wrapping(Wrapping::None),
                    Space::new().width(Length::Fill),
                    text(footer_right)
                        .size(FOOTER_FONT_SIZE)
                        .color(footer_right_color)
                        .wrapping(Wrapping::None),
                ]
                .align_y(Alignment::Center)
                .height(Length::Fixed(FOOTER_HEIGHT)),
            ]
            .padding(PAGE_PADDING),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(iced::Background::Color(bg)),
            ..Default::default()
        });

        base.into()
    }
}

/// 宽字符（CJK/假名/全角/圆点等），按 1.02em 保守估算（实测 1em）。
fn is_wide_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFD
            | 0x2190..=0x21FF
            | 0x25A0..=0x25FF
    )
}

/// 保守估算单个字符在 Microsoft YaHei 下的宽度（单位 px）。
///
/// 系数按实测宽度上界再留安全余量取整，宁可高估触发省略也不低估导致
/// 实际文本越过 292px 裁切：
/// - `M`/`W` 实测 ≈1.0em → 1.05em；其他大写 `O`/`N`/`Q` 实测 ≈0.79em → 0.82em；
/// - `m`/`w` 宽小写 → 1.0em；`u`/`q`/`p`/`o` 实测 ≈0.64em → 小写统一 0.67em；
/// - 窄字母 `i/l/j/f/t/r` 0.45em，`I/J` 0.48em；数字 0.64em；
/// - 空格 0.35em、`·` 0.42em、省略号 0.95em、ASCII 标点 0.45em、其它 0.70em。
fn estimate_char_width(ch: char, size: f32) -> f32 {
    let factor = if is_wide_char(ch) {
        1.02
    } else {
        match ch {
            ' ' => 0.35,
            '·' => 0.42,
            '…' => 0.95,
            'i' | 'l' | 'j' | 'f' | 't' | 'r' => 0.45,
            'I' | 'J' => 0.48,
            'm' | 'w' => 1.0,
            'M' | 'W' => 1.05,
            c if c.is_ascii_uppercase() => 0.82,
            c if c.is_ascii_digit() => 0.64,
            c if c.is_ascii_lowercase() => 0.67,
            c if c.is_ascii_punctuation() => 0.45,
            _ => 0.70,
        }
    };
    factor * size
}

/// 估算整段文本宽度；用于布局预算与省略号截断（保守偏宽，优先保证不溢出）。
fn estimate_text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| estimate_char_width(c, size)).sum()
}

/// 超宽时按字符截断并追加 `…`；宽度足够时原样返回。
fn ellipsize(text: &str, max_width: f32, size: f32) -> String {
    if estimate_text_width(text, size) <= max_width {
        return text.to_string();
    }
    let ell_w = estimate_char_width('…', size);
    if max_width < ell_w {
        return String::new();
    }
    let budget = max_width - ell_w;
    let mut out = String::new();
    let mut width = 0.0;
    for ch in text.chars() {
        let w = estimate_char_width(ch, size);
        if width + w > budget {
            break;
        }
        out.push(ch);
        width += w;
    }
    let mut result = out.trim_end().to_string();
    result.push('…');
    result
}

/// 顶行宽度预算：`[tagline, Fill, status1, gap, status2, gap, status3]`。
/// 自然宽度放得下时原样返回（三语正常文案必须走这条路径）；
/// 只有异常长文案才按比例截断并加省略号，保证不折行、不推高行高。
fn fit_top_row(
    tagline: &str,
    statuses: &[&str],
    max_width: f32,
    tagline_size: f32,
    status_size: f32,
    gap: f32,
) -> (String, Vec<String>) {
    let natural_tag = estimate_text_width(tagline, tagline_size);
    let gaps = gap * statuses.len().saturating_sub(1) as f32;
    let status_widths: Vec<f32> = statuses
        .iter()
        .map(|s| estimate_text_width(s, status_size))
        .collect();
    let total = natural_tag + gaps + status_widths.iter().sum::<f32>();
    if total <= max_width {
        return (
            tagline.to_string(),
            statuses.iter().map(|s| (*s).to_string()).collect(),
        );
    }
    let tag_budget = natural_tag.min((max_width * 0.32).max(0.0));
    let tag_out = ellipsize(tagline, tag_budget, tagline_size);
    let remaining = (max_width - estimate_text_width(&tag_out, tagline_size) - gaps).max(0.0);
    let per = if statuses.is_empty() {
        0.0
    } else {
        remaining / statuses.len() as f32
    };
    let out = statuses
        .iter()
        .map(|s| ellipsize(s, per, status_size))
        .collect();
    (tag_out, out)
}

/// 底部状态行宽度预算：优先保留右侧状态文本，超宽时截断左侧诊断文本。
fn fit_footer(left: &str, right: &str, max_width: f32, size: f32) -> (String, String) {
    let lw = estimate_text_width(left, size);
    let rw = estimate_text_width(right, size);
    if lw + rw <= max_width {
        return (left.to_string(), right.to_string());
    }
    let right_out = if rw > max_width * 0.5 {
        ellipsize(right, max_width * 0.5, size)
    } else {
        right.to_string()
    };
    let rw_used = estimate_text_width(&right_out, size);
    let left_budget = (max_width - rw_used - 4.0).max(0.0);
    let left_out = ellipsize(left, left_budget, size);
    (left_out, right_out)
}

/// 监听地址展示格式：IPv6 必须带方括号（`[::1]:44044`），与协议一致；
/// 非 IP 主机名（如 `localhost`）按原样拼接。
fn format_listen_addr(ip: &str, port: u32) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(addr) => std::net::SocketAddr::new(addr, u16::try_from(port).unwrap_or(0)).to_string(),
        Err(_) => format!("{ip}:{port}"),
    }
}

/// 运行态地址卡片展示：超宽时保留 `:port` 后缀并省略主机部分（IPv6 保留方括号）。
fn fit_listen_addr(ip: &str, port: u32, max_width: f32, size: f32) -> String {
    let full = format_listen_addr(ip, port);
    if estimate_text_width(&full, size) <= max_width {
        return full;
    }
    let suffix = format!(":{port}");
    let suffix_w = estimate_text_width(&suffix, size);
    let host_budget = (max_width - suffix_w).max(0.0);
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => {
            let brackets_w = estimate_text_width("[]", size);
            let inner_budget = (host_budget - brackets_w).max(0.0);
            let inner = ellipsize(&v6.to_string(), inner_budget, size);
            format!("[{inner}]{suffix}")
        }
        _ => {
            let host = ellipsize(ip, host_budget, size);
            format!("{host}{suffix}")
        }
    }
}

/// 诊断数值缩写：12345 → "12.3k"，2_000_000 → "2.0M"
fn short_num(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub(crate) fn latest_window_task<F>(mut operation: F) -> Task<Message>
where
    F: FnMut(iced::window::Id) -> Task<Message> + Send + 'static,
{
    iced::window::latest().then(move |id| match id {
        Some(id) => operation(id),
        None => Task::none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n;

    const LANGS: [&str; 3] = ["en-US", "zh-CN", "ja-JP"];

    fn text(code: &str, key: &str) -> String {
        i18n::text_for(code, key).unwrap_or_else(|| panic!("{code} 缺少 key {key}"))
    }

    fn fill_template(code: &str, key: &str, args: &[(&str, &str)]) -> String {
        let mut value = text(code, key);
        for (name, replacement) in args {
            value = value.replace(&format!("{{{name}}}"), replacement);
        }
        assert!(!value.contains('{'), "未替换占位符: {value} ({code}/{key})");
        value
    }

    /// 固定窗口高度预算：所有区块（含常驻 2 行提示区与底部状态行）必须放得下。
    #[test]
    fn layout_budget_fits_fixed_window() {
        let (width, height) = (CONTENT_WIDTH, CONTENT_HEIGHT);
        let (total, notice_height, line_height) = (
            LAYOUT_TOTAL_HEIGHT,
            NOTICE_HEIGHT,
            NOTICE_FONT_SIZE * LINE_HEIGHT_FACTOR * 2.0,
        );
        assert_eq!(width, 292.0);
        assert_eq!(height, 262.0);
        assert!(
            total <= height + 0.01,
            "布局总高 {total} 超出客户区 {height}"
        );
        let margin = height - total;
        assert!(margin >= 2.0, "布局余量过小: {margin}");
        assert!(notice_height + 0.01 >= line_height, "提示区至少应容纳 2 行");
    }

    /// 顶行所有三语状态组合都不截断、不溢出 292px（不会折行推挤下方布局）。
    #[test]
    fn top_row_fits_all_languages_without_ellipsis() {
        for code in LANGS {
            let tagline = text(code, "app.tagline");
            let statuses = [
                text(code, "status.stopped"),
                text(code, "status.connected"),
                text(code, "status.disconnected"),
                text(code, "status.waiting"),
            ];
            let vbs = [
                text(code, "status.vb_cable"),
                text(code, "status.vb_cable_missing"),
            ];
            let p2ps = [
                String::new(),
                text(code, "status.p2p_idle"),
                text(code, "status.p2p_busy"),
            ];
            for st in &statuses {
                for vb in &vbs {
                    for p2p in &p2ps {
                        let (tag_out, out) = fit_top_row(
                            &tagline,
                            &[st.as_str(), vb.as_str(), p2p.as_str()],
                            CONTENT_WIDTH,
                            TAGLINE_SIZE,
                            STATUS_SIZE,
                            TOP_ROW_GAP,
                        );
                        assert_eq!(tag_out, tagline, "{code}: tagline 被截断");
                        assert_eq!(
                            out,
                            vec![st.clone(), vb.clone(), p2p.clone()],
                            "{code}: 顶行状态被截断 ({st}|{vb}|{p2p})"
                        );
                        let total = estimate_text_width(&tag_out, TAGLINE_SIZE)
                            + out
                                .iter()
                                .map(|s| estimate_text_width(s, STATUS_SIZE))
                                .sum::<f32>()
                            + TOP_ROW_GAP * 2.0;
                        assert!(
                            total <= CONTENT_WIDTH + 0.01,
                            "{code}: 顶行超宽 {total:.1}px > {CONTENT_WIDTH}px ({st}|{vb}|{p2p})"
                        );
                    }
                }
            }
        }
    }

    /// 底部状态行：正常数值保持完整且 ≤292px；超长数值截断后仍不溢出且保留右侧状态。
    #[test]
    fn footer_fits_or_ellipsizes_within_width() {
        let rights = [
            "",
            "footer.reverse_on",
            "footer.reverse_off",
            "footer.discoverable",
            "footer.muted",
        ];
        for code in LANGS {
            for right_key in rights {
                let right = if right_key.is_empty() {
                    String::new()
                } else {
                    text(code, right_key)
                };
                for (ms, dropped, underrun, typical) in
                    [("120", "0", "0", true), ("999", "12.3k", "1.0M", false)]
                {
                    let left = fill_template(
                        code,
                        "footer.latency",
                        &[("ms", ms), ("dropped", dropped), ("underrun", underrun)],
                    );
                    let (left_out, right_out) =
                        fit_footer(&left, &right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
                    let total = estimate_text_width(&left_out, FOOTER_FONT_SIZE)
                        + estimate_text_width(&right_out, FOOTER_FONT_SIZE);
                    assert!(
                        total <= CONTENT_WIDTH + 0.01,
                        "{code}/{right_key}: 底部超宽 {total:.1} ({left_out} | {right_out})"
                    );
                    assert_eq!(right_out, right, "{code}/{right_key}: 右侧状态不应被截断");
                    if typical {
                        assert_eq!(left_out, left, "{code}/{right_key}: 正常数值不应被截断");
                    }
                }
            }
            let broadcast = fill_template(code, "footer.broadcast_addr", &[("port", "44043")]);
            assert!(
                estimate_text_width(&broadcast, FOOTER_FONT_SIZE) <= CONTENT_WIDTH + 0.01,
                "{code}: 广播地址超宽: {broadcast}"
            );
            let (left_out, _) = fit_footer(&broadcast, "", CONTENT_WIDTH, FOOTER_FONT_SIZE);
            assert_eq!(left_out, broadcast);

            // 运行且未连接时的真实组合：广播地址 + 可发现/静音，两者都不得省略。
            for right_key in ["footer.discoverable", "footer.muted"] {
                let right = text(code, right_key);
                let (left_out, right_out) =
                    fit_footer(&broadcast, &right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
                assert_eq!(
                    left_out, broadcast,
                    "{code}/{right_key}: 广播地址不应被截断"
                );
                assert_eq!(right_out, right, "{code}/{right_key}: 右侧状态不应被截断");
                let total = estimate_text_width(&left_out, FOOTER_FONT_SIZE)
                    + estimate_text_width(&right_out, FOOTER_FONT_SIZE);
                assert!(
                    total <= CONTENT_WIDTH + 0.01,
                    "{code}/{right_key}: 底栏组合超宽 {total:.1} ({left_out} | {right_out})"
                );
            }
        }
    }

    /// 按钮文字预算：三语标签在 3 等分按钮内不折行、不溢出。
    #[test]
    fn button_labels_fit_budget() {
        for code in LANGS {
            for key in [
                "ui.start",
                "ui.stop",
                "ui.auto_start",
                "ui.reverse_stream",
                "ui.not_enabled",
            ] {
                let label = text(code, key);
                let width = estimate_text_width(&label, BUTTON_FONT_SIZE);
                assert!(
                    width <= BUTTON_TEXT_WIDTH + 0.01,
                    "{code}/{key}: 按钮文字超宽 {width:.1} > {BUTTON_TEXT_WIDTH:.1}: {label}"
                );
            }
        }
    }

    /// 运行态地址：IPv6 必须带方括号，长地址省略主机但保留端口且不超宽。
    #[test]
    fn listen_addr_formats_ipv6_with_brackets_and_fits() {
        assert_eq!(format_listen_addr("0.0.0.0", 44044), "0.0.0.0:44044");
        assert_eq!(format_listen_addr("127.0.0.1", 44044), "127.0.0.1:44044");
        assert_eq!(format_listen_addr("::1", 44044), "[::1]:44044");
        assert_eq!(format_listen_addr("fe80::1", 44044), "[fe80::1]:44044");
        assert_eq!(format_listen_addr("localhost", 44044), "localhost:44044");

        assert_eq!(
            fit_listen_addr("::1", 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE),
            "[::1]:44044"
        );
        assert_eq!(
            fit_listen_addr("0.0.0.0", 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE),
            "0.0.0.0:44044"
        );
        // 常见生效地址在保守估算下不触发省略
        for (ip, expected) in [
            ("127.0.0.1", "127.0.0.1:44044"),
            ("localhost", "localhost:44044"),
            ("fe80::1", "[fe80::1]:44044"),
        ] {
            let fitted = fit_listen_addr(ip, 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE);
            assert_eq!(fitted, expected, "{ip}");
            assert!(
                estimate_text_width(&fitted, ADDRESS_LABEL_SIZE) <= CARD_INNER_WIDTH + 0.01,
                "{ip} 地址超宽: {fitted}"
            );
        }

        let long_ip = "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";
        let full = format_listen_addr(long_ip, 44044);
        assert!(full.starts_with('[') && full.ends_with("]:44044"), "{full}");
        let fitted = fit_listen_addr(long_ip, 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE);
        assert!(
            fitted.starts_with('[') && fitted.ends_with("]:44044"),
            "{fitted}"
        );
        assert!(fitted.contains('…'), "长 IPv6 应省略: {fitted}");
        assert!(
            estimate_text_width(&fitted, ADDRESS_LABEL_SIZE) <= CARD_INNER_WIDTH + 0.01,
            "长 IPv6 仍超宽: {fitted}"
        );
    }

    #[test]
    fn ellipsize_is_bounded_and_deterministic() {
        assert_eq!(ellipsize("abc", 100.0, 10.0), "abc");
        let out = ellipsize("abcdefghijklmnopqrstuvwxyz", 60.0, 10.0);
        assert!(out.ends_with('…'));
        assert!(estimate_text_width(&out, 10.0) <= 60.01);
        assert!(ellipsize("abcdef", 1.0, 10.0).is_empty());
    }

    /// 提示区必须为内嵌滚动条预留布局宽度，文字宽度已扣除滚动条与间距；
    /// 固定 320×290 与 2 行提示区高度预算保持不变。
    #[test]
    fn notice_text_width_reserves_embedded_scrollbar() {
        assert_eq!(
            NOTICE_TEXT_WIDTH,
            CONTENT_WIDTH - NOTICE_SCROLLBAR_WIDTH - NOTICE_SCROLLBAR_SPACING
        );
        const {
            assert!(NOTICE_SCROLLBAR_WIDTH > 0.0);
            assert!(NOTICE_SCROLLBAR_SPACING > 0.0);
            assert!(NOTICE_TEXT_WIDTH < CONTENT_WIDTH);
        }
        assert!(
            (NOTICE_HEIGHT - NOTICE_FONT_SIZE * LINE_HEIGHT_FACTOR * NOTICE_MAX_LINES).abs()
                < 0.001,
            "2 行提示区高度预算不得改变"
        );
    }

    /// 新估算系数必须是 Microsoft YaHei 实测宽度的保守上界：
    /// 宽大写 1.0–1.05em、O/N/Q ≥0.79em、u/q/p/o ≥0.64em，且不超过 1.05em 上限。
    #[test]
    fn estimate_char_width_is_conservative_upper_bound() {
        let size = 100.0;
        let measured_lower_bounds = [
            ('M', 100.0),
            ('W', 100.0),
            ('m', 90.0),
            ('w', 90.0),
            ('O', 79.0),
            ('N', 79.0),
            ('Q', 79.0),
            ('u', 64.0),
            ('q', 64.0),
            ('p', 64.0),
            ('o', 64.0),
            ('一', 100.0),
            ('●', 100.0),
        ];
        for (ch, lower) in measured_lower_bounds {
            let width = estimate_char_width(ch, size);
            assert!(
                width >= lower - 0.001,
                "{ch} 估算 {width} 低于实测下界 {lower}"
            );
            assert!(
                width <= 1.05 * size + 0.001,
                "{ch} 估算 {width} 超过 1.05em 安全上限"
            );
        }
        // 代表性最坏宽的字符宽度应明显高于旧系数（避免回退）
        assert!(estimate_char_width('W', size) >= 1.0 * size);
        assert!(estimate_char_width('O', size) > 0.79 * size);
        assert!(estimate_char_width('u', size) > 0.64 * size);
    }

    /// 合成大写宽字母最坏组合：必须真的超宽，且截断后各段/合计均不超预算。
    #[test]
    fn synthetic_wide_uppercase_text_is_truncated_within_budget() {
        let tagline = "WWWWWWWWWW MMMMMM";
        let statuses = ["● MMMMMMMMMM", "● OOOOOOOOOO", "● QQQQQQQQQQ"];
        let natural = estimate_text_width(tagline, TAGLINE_SIZE)
            + TOP_ROW_GAP * 2.0
            + statuses
                .iter()
                .map(|s| estimate_text_width(s, STATUS_SIZE))
                .sum::<f32>();
        assert!(
            natural > CONTENT_WIDTH,
            "合成串需超宽才能覆盖截断路径（{natural:.1}）"
        );

        let (tag_out, out) = fit_top_row(
            tagline,
            &statuses,
            CONTENT_WIDTH,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );
        assert!(tag_out.ends_with('…'), "超宽 tagline 必须截断: {tag_out}");
        assert!(
            out.iter().all(|s| s.ends_with('…')),
            "超宽状态必须截断: {out:?}"
        );
        let fitted = estimate_text_width(&tag_out, TAGLINE_SIZE)
            + TOP_ROW_GAP * 2.0
            + out
                .iter()
                .map(|s| estimate_text_width(s, STATUS_SIZE))
                .sum::<f32>();
        assert!(
            fitted <= CONTENT_WIDTH + 0.01,
            "截断后顶行仍超宽 {fitted:.1} > {CONTENT_WIDTH}: {tag_out} | {out:?}"
        );
        for status in &out {
            assert!(
                estimate_text_width(status, STATUS_SIZE)
                    <= (CONTENT_WIDTH
                        - estimate_text_width(&tag_out, TAGLINE_SIZE)
                        - TOP_ROW_GAP * 2.0)
                        / 3.0
                        + 0.01,
                "单段状态超预算: {status}"
            );
        }
    }

    /// 合成大写宽字母底栏/长主机名：截断后估算宽度不超过可用预算。
    #[test]
    fn synthetic_wide_uppercase_footer_and_address_stay_within_budget() {
        let left = "WWWWWWWWWWWW MMMMMMMMMMMM QQQQQQQQQQ";
        let right = "● WWWW MMMMM";
        let (left_out, right_out) = fit_footer(left, right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
        assert!(left_out.ends_with('…'), "超宽左侧诊断应截断: {left_out}");
        assert_eq!(right_out, right, "右侧状态应保留");
        let total = estimate_text_width(&left_out, FOOTER_FONT_SIZE)
            + estimate_text_width(&right_out, FOOTER_FONT_SIZE);
        assert!(
            total <= CONTENT_WIDTH + 0.01,
            "底栏截断后仍超宽 {total:.1}: {left_out} | {right_out}"
        );

        let long_host = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW.example";
        let fitted = fit_listen_addr(long_host, 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE);
        assert!(fitted.ends_with(":44044"), "{fitted}");
        assert!(fitted.contains('…'), "长主机名应省略: {fitted}");
        assert!(
            estimate_text_width(&fitted, ADDRESS_LABEL_SIZE) <= CARD_INNER_WIDTH + 0.01,
            "长主机名地址仍超宽: {fitted}"
        );
    }
}
