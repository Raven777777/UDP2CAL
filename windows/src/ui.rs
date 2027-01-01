//! iced 界面渲染。

use crate::app::{AppState, Message, NoticeLevel, address_input_locked};
use crate::diag::LATENCY_MS;
use crate::i18n::{t, tf};
use crate::net::format_listen_addr;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{LineHeight, Wrapping};
use iced::widget::{
    Space, button, column, container, progress_bar, row, scrollable, stack, text, text_input,
};
use iced::{Alignment, Color, Element, Length, Task};
use std::sync::atomic::Ordering;

/// 端口输入框占位符：监听端口是编译期常量，每次重绘无需重新格式化。
static PORT_PLACEHOLDER: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| crate::protocol::DEFAULT_LISTEN_PORT.to_string());

// ── 布局预算（纯常量，测试校验总高 ≤ 客户区）──
// 窗口固定 320×290：内容区 292×262。字号/间距/内边距恢复原版（7d9bb87）视觉刻度；
// 基础列不含任何常驻提示高度，提示出现时以浮层覆盖统计卡区域，不制造空行也不挤占布局。
pub(crate) const WINDOW_WIDTH: f32 = 320.0;
pub(crate) const WINDOW_HEIGHT: f32 = 290.0;
pub(crate) const PAGE_PADDING: f32 = 14.0;
pub(crate) const CONTENT_WIDTH: f32 = WINDOW_WIDTH - PAGE_PADDING * 2.0;
pub(crate) const CONTENT_HEIGHT: f32 = WINDOW_HEIGHT - PAGE_PADDING * 2.0;

const LINE_HEIGHT_FACTOR: f32 = 1.3;

const TAGLINE_SIZE: f32 = 20.0;
const STATUS_SIZE: f32 = 11.0;
const TOP_ROW_GAP: f32 = 8.0;
/// 顶行自然行高（20×1.3），固定后不会因文本折行把下方整列推低。
const TOP_ROW_HEIGHT: f32 = TAGLINE_SIZE * LINE_HEIGHT_FACTOR;

const CARD_PADDING: f32 = 10.0;
const ADDRESS_LABEL_SIZE: f32 = 14.0;
const ADDRESS_LABEL_GAP: f32 = 4.0;
const ADDRESS_FIELD_HEIGHT: f32 = 32.0;
const ADDRESS_CARD_HEIGHT: f32 = CARD_PADDING * 2.0
    + ADDRESS_LABEL_SIZE * LINE_HEIGHT_FACTOR
    + ADDRESS_LABEL_GAP
    + ADDRESS_FIELD_HEIGHT;

const STATS_LABEL_SIZE: f32 = 12.0;
const STATS_VALUE_GAP: f32 = 2.0;
const STATS_VALUE_SIZE: f32 = 22.0;
const STATS_BAR_GAP: f32 = 6.0;
const STATS_BAR_HEIGHT: f32 = 3.0;
const STATS_CARD_HEIGHT: f32 = CARD_PADDING * 2.0
    + STATS_LABEL_SIZE * LINE_HEIGHT_FACTOR
    + STATS_VALUE_GAP
    + STATS_VALUE_SIZE * LINE_HEIGHT_FACTOR
    + STATS_BAR_GAP
    + STATS_BAR_HEIGHT;

const BUTTON_HEIGHT: f32 = 34.0;
const BUTTON_FONT_SIZE: f32 = 16.0;
const BUTTON_GAP: f32 = 8.0;
#[cfg(test)]
const BUTTON_COUNT: f32 = 3.0;
const BUTTON_PADDING_X: f32 = 6.0;
#[cfg(test)]
const BUTTON_TEXT_WIDTH: f32 =
    (CONTENT_WIDTH - BUTTON_GAP * (BUTTON_COUNT - 1.0)) / BUTTON_COUNT - BUTTON_PADDING_X * 2.0;

const FOOTER_FONT_SIZE: f32 = 10.0;
const FOOTER_HEIGHT: f32 = FOOTER_FONT_SIZE * LINE_HEIGHT_FACTOR;
const SECTION_GAP: f32 = 8.0;
const STATS_TO_BUTTONS_GAP: f32 = 15.0;
/// 按钮行到基础底栏的固定间距（原版无提示时的间距）；提示改为浮层后不再变化。
const BUTTONS_TO_FOOTER_GAP: f32 = 6.0;
const CARD_INNER_WIDTH: f32 = CONTENT_WIDTH - CARD_PADDING * 2.0;

const LAYOUT_TOTAL_HEIGHT: f32 = TOP_ROW_HEIGHT
    + SECTION_GAP
    + ADDRESS_CARD_HEIGHT
    + SECTION_GAP
    + STATS_CARD_HEIGHT
    + STATS_TO_BUTTONS_GAP
    + BUTTON_HEIGHT
    + BUTTONS_TO_FOOTER_GAP
    + FOOTER_HEIGHT;

// ── 提示浮层（不参与基础布局，覆盖统计卡区域）──
const NOTICE_FONT_SIZE: f32 = 11.0;
const NOTICE_MAX_LINES: f32 = 4.0;
const NOTICE_PADDING_Y: f32 = 6.0;
const NOTICE_PADDING_X: f32 = 8.0;
/// 提示浮层内嵌滚动条的宽度与和文字之间的间距：滚动时由 iced 纳入布局，
/// 文字宽度再扣除它们，最右字符不会被滚动条遮挡。
const NOTICE_SCROLLBAR_WIDTH: f32 = 4.0;
const NOTICE_SCROLLBAR_SPACING: f32 = 4.0;
/// 非滚动时文字可用宽度：卡片内宽（292 - 2×8 = 276）。
const NOTICE_TEXT_WIDTH: f32 = CONTENT_WIDTH - NOTICE_PADDING_X * 2.0;
/// 需要滚动时再扣除内嵌滚动条与间距（276 - 4 - 4 = 268）。
const NOTICE_SCROLL_TEXT_WIDTH: f32 =
    NOTICE_TEXT_WIDTH - NOTICE_SCROLLBAR_WIDTH - NOTICE_SCROLLBAR_SPACING;
/// 浮层卡片顶部在内容坐标系中的位置：正好是统计卡顶部。
const NOTICE_OVERLAY_TOP: f32 = TOP_ROW_HEIGHT + SECTION_GAP + ADDRESS_CARD_HEIGHT + SECTION_GAP;
/// 浮层固定高度等于统计卡高度；≤4 行垂直居中，超过 4 行时在卡片内滚动。
const NOTICE_OVERLAY_MAX_HEIGHT: f32 = STATS_CARD_HEIGHT;
/// 浮层内容区高度（固定卡片高 - 上下内边距）：75.2 - 12 = 63.2，
/// 4 行文字（11×1.3×4 = 57.2）可完整容纳并居中。
#[cfg(test)]
const NOTICE_CONTENT_HEIGHT: f32 = NOTICE_OVERLAY_MAX_HEIGHT - NOTICE_PADDING_Y * 2.0;
/// 浮层叠在窗口坐标系上（基础列已有 PAGE_PADDING 上内边距），
/// 加回 PAGE_PADDING 后卡片才正好从统计卡顶部开始，不压住地址输入卡。
const NOTICE_OVERLAY_WINDOW_TOP: f32 = PAGE_PADDING + NOTICE_OVERLAY_TOP;

/// 地址输入框背景/默认边框颜色（`input_style` 与只读展示框共用）。
const FIELD_BACKGROUND: Color = Color::from_rgb(0.18, 0.18, 0.22);
const FIELD_BORDER: Color = Color::from_rgb(0.25, 0.25, 0.30);

/// 文本输入框样式：除边框颜色外与默认暗色主题一致。
fn input_style(
    border: Color,
) -> impl Fn(&iced::theme::Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let base = text_input::default(&iced::theme::Theme::Dark, status);
        text_input::Style {
            background: iced::Background::Color(FIELD_BACKGROUND),
            border: iced::Border {
                radius: 5.0.into(),
                color: border,
                width: 1.0,
            },
            ..base
        }
    }
}

/// pending 期间的只读展示框：外观与尺寸与 `text_input` 一致（字号 16、
/// 行高 1.3、`[5, 8]` 内边距、同款背景/边框），但不可聚焦、不渲染 `text_input`，
/// 因此不会唤起 IME 或残留组合态。
fn readonly_field<'a>(value: &'a str, width: f32, border: Color) -> Element<'a, Message> {
    container(
        text(value)
            .size(16)
            .color(Color::from_rgb(0.90, 0.90, 0.90))
            .wrapping(Wrapping::None),
    )
    .padding([5, 8])
    .width(width)
    .align_y(Alignment::Center)
    .clip(true)
    .style(move |_| container::Style {
        text_color: Some(Color::from_rgb(0.90, 0.90, 0.90)),
        background: Some(iced::Background::Color(FIELD_BACKGROUND)),
        border: iced::Border {
            radius: 5.0.into(),
            color: border,
            width: 1.0,
        },
        ..Default::default()
    })
    .into()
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

        // P2P 状态（TYPE_CONNECT 独占绑定）迁移到底栏右侧显示：
        // 顶行只保留连接状态与 VB-Cable 状态，避免三语长文案把顶行挤爆。
        let p2p = self.session.p2p();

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
        //   已启动未连上  → 广播地址 + P2P 占用 / 可被发现状态（单播应答发现服务）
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
        } else if p2p.is_busy() {
            // P2P 已占用时优先提示占用（橙色与旧顶行一致），其余情况再显示发现状态。
            (t("status.p2p_busy"), Color::from_rgb(0.95, 0.55, 0.15))
        } else {
            // 不变量：`is_running` 与 `session.running()` 同步（启动/停止与
            // AUTOSTART 路径在 app.rs 同步设置）；运行、未连接且 P2P 空闲时，
            // 常驻监听线程按请求单播应答，手机端可发现本机（无周期广播状态机）。
            (t("footer.discoverable"), accent)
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

        // 提示浮层：不占基础布局，有提示时盖在统计卡区域（见下方 stack）。
        // 文案在渲染时按当前语言取词。后台应用防火墙规则期间保持静默：成功不弹浮层，
        // 失败后由结果处理写入 Error 再显示；仅当 pending 期间已有局部 Error（如自启
        // 保存失败）才显示该错误，Start 按钮仍按 pending 禁用。
        let notice_view: Option<(String, NoticeLevel)> = if pending {
            self.notice
                .as_ref()
                .filter(|notice| notice.level() == NoticeLevel::Error)
                .map(|notice| (notice.render(), notice.level()))
        } else {
            self.active_notice()
                .map(|notice| (notice.render(), notice.level()))
        };
        // 顶行：只保留 tagline + 连接状态 + VB-Cable 状态（P2P 状态已迁到底栏右侧）。
        // 文本全部禁止折行并做宽度预算：三语正常文案原样显示，极端超长才省略。
        let tagline = t("app.tagline");
        let (tagline_fit, status_fit) = fit_top_row(
            &tagline,
            &[st.as_str(), vb_str.as_str()],
            CONTENT_WIDTH,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );

        // 有提示时用等高空位替换统计卡：底层旧码率/电平数字、进度条与边框
        // 不会从浮层下方透出，基础列总高不变（无布局位移）；无提示时照常渲染统计卡。
        let stats: Element<'_, Message> = if notice_view.is_some() {
            Space::new().height(STATS_CARD_HEIGHT).into()
        } else {
            container(column![
                row![
                    column![
                        text(t("ui.bitrate")).size(STATS_LABEL_SIZE).color(dim),
                        Space::new().height(STATS_VALUE_GAP),
                        row![
                            text(format!("{:.0}", self.last_bitrate as u32)).size(STATS_VALUE_SIZE),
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
                            background: iced::Background::Color(Color::from_rgb(0.18, 0.18, 0.22)),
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
            .style(card_style(card_bg, border_color))
            .into()
        };

        let base: Element<'_, Message> = container(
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
                        // pending 期间改为只读展示框：启动任务携带点击时的地址/端口，
                        // 完成后统一回写，避免中途编辑与结果互相覆盖；只读框不渲染
                        // text_input，避免仍可获焦并唤起 IME。
                        let locked = address_input_locked(pending);
                        let port_border = if self.port_valid { FIELD_BORDER } else { red };
                        if locked {
                            row![
                                readonly_field(&self.ip_input, 148.0, FIELD_BORDER),
                                text(" : ").size(16).color(dim),
                                readonly_field(&self.port_input, 68.0, port_border),
                            ]
                            .height(ADDRESS_FIELD_HEIGHT)
                            .align_y(Alignment::Center)
                        } else {
                            row![
                                text_input("0.0.0.0", &self.ip_input)
                                    .on_input(Message::IpChanged)
                                    .width(148)
                                    .padding([5, 8])
                                    .style(input_style(FIELD_BORDER)),
                                text(" : ").size(16).color(dim),
                                text_input(PORT_PLACEHOLDER.as_str(), &self.port_input)
                                    .on_input(Message::PortChanged)
                                    .width(68)
                                    .padding([5, 8])
                                    .style(input_style(port_border)),
                            ]
                            .height(ADDRESS_FIELD_HEIGHT)
                            .align_y(Alignment::Center)
                        }
                    },
                ])
                .padding(CARD_PADDING)
                .width(Length::Fill)
                .style(card_style(card_bg, border_color)),
                Space::new().height(SECTION_GAP),
                stats,
                Space::new().height(STATS_TO_BUTTONS_GAP),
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
                Space::new().height(BUTTONS_TO_FOOTER_GAP),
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
        })
        .into();

        // 根控件类型必须稳定：始终为 Stack 且 base 固定为子项 0。无提示时仅含
        // base；提示浮层只能通过 Stack::push 追加/随状态移除，base 子树在控件树
        // 中的位置不变，iced `Tree::diff` 不会重建它，text_input 的焦点/光标/
        // IME 组合态/选区得以保留（若返回类型在 Container 与 Stack 间切换，
        // 整棵控件树会被重建）。无提示时不渲染浮层，视觉与基础布局一致。
        let mut root = stack![base].width(Length::Fill).height(Length::Fill);

        if let Some((content, level)) = notice_view {
            // 提示浮层：叠在基础界面之上，只覆盖无交互的统计卡区域
            // （顶行、地址输入卡、三个按钮与底栏都保持可操作）。
            let (notice_border, notice_text_color) = if level == NoticeLevel::Error {
                (red, red)
            } else {
                (
                    Color::from_rgb(0.35, 0.45, 0.55),
                    Color::from_rgb(0.62, 0.70, 0.78),
                )
            };
            let needs_scroll = notice_needs_scroll(&content);
            // 非滚动时文字宽 276；滚动时再扣滚动条宽 4 + 间距 4 = 268，
            // 由内嵌滚动条纳入布局，最右字符不会被遮挡。
            let notice_text_width = if needs_scroll {
                NOTICE_SCROLL_TEXT_WIDTH
            } else {
                NOTICE_TEXT_WIDTH
            };
            let notice_text = text(content)
                .size(NOTICE_FONT_SIZE)
                .line_height(LineHeight::Relative(LINE_HEIGHT_FACTOR))
                .wrapping(Wrapping::WordOrGlyph)
                .color(notice_text_color)
                .width(Length::Fixed(notice_text_width));
            let notice_body: Element<'_, Message> = if needs_scroll {
                scrollable(notice_text)
                    .direction(Direction::Vertical(
                        Scrollbar::new()
                            .width(NOTICE_SCROLLBAR_WIDTH)
                            .scroller_width(NOTICE_SCROLLBAR_WIDTH)
                            .spacing(NOTICE_SCROLLBAR_SPACING),
                    ))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into()
            } else {
                // ≤4 行：内容区（63.2）内垂直居中；clip 兜底防止估算失准溢出卡片。
                container(notice_text)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_y(Alignment::Center)
                    .clip(true)
                    .into()
            };
            let notice_card = container(notice_body)
                .padding([NOTICE_PADDING_Y, NOTICE_PADDING_X])
                .width(Length::Fill)
                .height(Length::Fixed(NOTICE_OVERLAY_MAX_HEIGHT))
                .clip(true)
                .style(card_style(Color::from_rgb(0.16, 0.16, 0.20), notice_border));
            // 外层覆盖整个窗口：顶部留出统计卡之前的顶行 + 地址卡区域，
            // 水平内边距与基础列一致（292px 宽）；外层/卡片均为非交互控件，
            // Stack 会把未捕获的事件继续传给底层基础界面。
            let overlay = container(column![
                Space::new().height(NOTICE_OVERLAY_WINDOW_TOP),
                notice_card,
                Space::new().height(Length::Fill),
            ])
            .padding([0.0, PAGE_PADDING])
            .width(Length::Fill)
            .height(Length::Fill);

            root = root.push(overlay);
        }
        root.into()
    }
}

/// 宽字符（CJK/假名/全角等），实测 Microsoft YaHei advance 为 1em。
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

/// 单个字符在 Microsoft YaHei 下的 advance 系数（em）。
///
/// 系数用 `C:/Windows/Fonts/msyh.ttc`（PIL `ImageFont.getlength`）按 1000px 字号
/// 实测后**向上取整到 0.01em**（显式符号再留约 1–2% 余量）；
/// 宽字符实测 1.00em，统一留 ~1% 余量取 1.01em。
/// 不再叠加旧版的全局大比例系数（旧版 `●` 被当成 1.02em、字母普遍虚高 10–34%，
/// 导致正常三语文案被判超宽而被迫缩小字号）。特殊符号必须显式列出：
/// `●` 0.652→0.66、`○` 0.604→0.61、`·` 0.241→0.25、`…` 0.813→0.82、空格 0.296→0.30；
/// 破折号/弯引号/版权/数学符号等见下（如 `—` 1.08→1.10、`“”‘’` 1.00→1.02）。
/// 未列出且非宽字符的回退取保守上界 1.15em（不再用 0.70em，避免低估符号宽度）；
/// 宽字符保持 1.01em。
fn char_width_factor(ch: char) -> f32 {
    match ch {
        ' ' => 0.30,
        '!' => 0.32,
        '"' => 0.44,
        '#' => 0.64,
        '$' => 0.59,
        '%' => 0.89,
        '&' => 0.87,
        '\'' => 0.26,
        '(' | ')' => 0.34,
        '*' => 0.46,
        '+' => 0.75,
        ',' => 0.25,
        '-' => 0.44,
        '.' => 0.25,
        '/' => 0.43,
        '0'..='9' => 0.59,
        ':' | ';' => 0.25,
        '<' | '=' | '>' => 0.75,
        '?' => 0.49,
        '@' => 1.04,
        'A' => 0.71,
        'B' => 0.63,
        'C' => 0.67,
        'D' => 0.77,
        'E' => 0.55,
        'F' => 0.54,
        'G' => 0.75,
        'H' => 0.78,
        'I' => 0.30,
        'J' => 0.40,
        'K' => 0.64,
        'L' => 0.52,
        'M' => 0.98,
        'N' => 0.82,
        'O' => 0.82,
        'P' => 0.62,
        'Q' => 0.82,
        'R' => 0.66,
        'S' => 0.58,
        'T' => 0.58,
        'U' => 0.75,
        'V' => 0.68,
        'W' => 1.02,
        'X' => 0.65,
        'Y' => 0.61,
        'Z' => 0.62,
        '[' | ']' | '{' | '}' => 0.34,
        '\\' => 0.42,
        '^' => 0.75,
        '_' => 0.45,
        '`' => 0.30,
        'a' => 0.56,
        'b' => 0.64,
        'c' => 0.51,
        'd' => 0.64,
        'e' => 0.57,
        'f' => 0.35,
        'g' => 0.64,
        'h' => 0.62,
        'i' | 'j' | 'l' => 0.27,
        'k' => 0.55,
        'm' => 0.94,
        'n' => 0.62,
        'o' => 0.64,
        'p' | 'q' => 0.64,
        'r' => 0.39,
        's' => 0.47,
        't' => 0.38,
        'u' => 0.62,
        'v' => 0.53,
        'w' => 0.79,
        'x' => 0.51,
        'y' => 0.53,
        'z' => 0.50,
        '|' => 0.27,
        '~' => 0.75,
        '·' => 0.25,
        '…' => 0.82,
        // 常见排版/数学符号：PIL 实测 em 向上取整并留 ~1–2% 余量（0.01em）。
        '\u{2013}' => 0.55,                                        // – 0.540
        '\u{2014}' => 1.10,                                        // — 1.080
        '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' => 1.02, // ‘ ’ “ ” 1.000
        '\u{201A}' | '\u{201E}' => 0.51,                           // ‚ „ 0.500
        '\u{201B}' => 0.26,                                        // ‛ 0.255
        '\u{201F}' => 0.71,                                        // ‟ 0.697
        '\u{2012}' => 0.71,                                        // ‒ 0.697
        '\u{2015}' => 0.46,                                        // ― 0.448
        '\u{00A9}' | '\u{00AE}' => 0.98,                           // © ® 0.959
        '\u{2122}' => 0.85,                                        // ™ 0.834
        '\u{00B0}' => 0.42,                                        // ° 0.408
        '\u{00B1}' | '\u{00D7}' | '\u{00F7}' | '\u{2264}' | '\u{2265}' | '\u{2260}'
        | '\u{2212}' => 0.76, // ± × ÷ ≤ ≥ ≠ − 0.742
        '\u{221E}' => 0.90,                                        // ∞ 0.882
        '\u{03A9}' => 0.83,                                        // Ω 0.817
        '\u{2605}' => 0.83,                                        // ★ 0.816
        '\u{2022}' => 0.45,                                        // • 0.439
        '\u{00A7}' => 0.50,                                        // § 0.488
        '\u{00B5}' => 0.64,                                        // µ 0.629
        '\u{20AC}' | '\u{00A3}' | '\u{00A5}' => 0.60,              // € £ ¥ 0.586–0.587
        '\u{00AB}' | '\u{00BB}' => 0.57,                           // « » 0.556
        '\u{2030}' => 1.33,                                        // ‰ 1.313
        '\u{2116}' => 1.23,                                        // № 1.222
        '\u{2103}' | '\u{2109}' | '\u{2208}' | '\u{22A5}' => 1.02, // ℃ ℉ ∈ ⊥ 1.000
        '●' => 0.66,
        '○' => 0.61,
        c if is_wide_char(c) => 1.01,
        // 未列出的非宽字符取保守上界（实测常见符号最高 ~1.08em），不再低估。
        _ => 1.15,
    }
}

/// 估算单个字符在 Microsoft YaHei 下的宽度（单位 px）。
fn estimate_char_width(ch: char, size: f32) -> f32 {
    char_width_factor(ch) * size
}

/// 估算整段文本宽度；用于布局预算、省略号截断与提示折行估算。
fn estimate_text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| estimate_char_width(c, size)).sum()
}

/// 估算提示文本在给定宽度下的折行数（与 iced `Wrapping::WordOrGlyph` 对齐）：
/// - 空文本 0 行；按 `\n` 分段，每段至少 1 行（空行也占 1 行）；
/// - 空白连续段、ASCII 单词、宽字符（CJK/假名等逐字可断）分别作为排布单元；
///   单词放不下时先换行，单词本身超宽时再按字符贪心折断；
/// - 宽度取自 `estimate_text_width`（保守上界）并再留 2% 余量，估算偏多时触发滚动而非截断。
fn estimate_wrapped_lines(content: &str, max_width: f32, size: f32) -> usize {
    if content.is_empty() {
        return 0;
    }
    if max_width <= 0.0 {
        return usize::MAX;
    }
    // 略保守的可用宽度（留 2% 余量），避免渲染/字号取整差异导致少算一行。
    let max_width = max_width * 0.98;
    let mut total = 0usize;
    for paragraph in content.split('\n') {
        let mut lines = 1usize;
        let mut line_width = 0.0f32;
        let mut chars = paragraph.chars().peekable();
        while let Some(&first) = chars.peek() {
            if first == ' ' {
                let mut space_width = 0.0;
                while let Some(&c) = chars.peek() {
                    if c != ' ' {
                        break;
                    }
                    chars.next();
                    space_width += estimate_char_width(c, size);
                }
                if line_width > 0.0 && line_width + space_width > max_width {
                    lines += 1;
                    line_width = 0.0;
                } else {
                    line_width += space_width;
                }
            } else if is_wide_char(first) {
                chars.next();
                let char_width = estimate_char_width(first, size);
                if line_width > 0.0 && line_width + char_width > max_width {
                    lines += 1;
                    line_width = 0.0;
                }
                line_width += char_width;
            } else {
                // 连续非空白、非宽字符组成一个单词（iced 优先在空格处折行）。
                let mut word = String::new();
                while let Some(&c) = chars.peek() {
                    if c == ' ' || is_wide_char(c) {
                        break;
                    }
                    chars.next();
                    word.push(c);
                }
                let word_width = estimate_text_width(&word, size);
                if word_width <= max_width {
                    if line_width > 0.0 && line_width + word_width > max_width {
                        lines += 1;
                        line_width = 0.0;
                    }
                    line_width += word_width;
                } else {
                    if line_width > 0.0 {
                        lines += 1;
                        line_width = 0.0;
                    }
                    for c in word.chars() {
                        let char_width = estimate_char_width(c, size);
                        if line_width > 0.0 && line_width + char_width > max_width {
                            lines += 1;
                            line_width = 0.0;
                        }
                        line_width += char_width;
                    }
                }
            }
        }
        total += lines;
    }
    total
}

/// 提示是否需要滚动：估算行数超过 `NOTICE_MAX_LINES`（4 行）才启用滚动条，
/// 否则文字在固定高度卡片内垂直居中（卡片始终与统计卡同高，不出现空滚动条轨道）。
fn notice_needs_scroll(content: &str) -> bool {
    estimate_wrapped_lines(content, NOTICE_TEXT_WIDTH, NOTICE_FONT_SIZE) > NOTICE_MAX_LINES as usize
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

/// 顶行宽度预算：`[tagline, Fill, status1, gap, status2]`（P2P 状态不在顶行）。
/// 自然宽度放得下时原样返回（三语正常文案必须走这条路径）；
/// 只有异常长文案才截断并加省略号，保证不折行、不推高行高：
/// 1. 需求优先：先完整保留所有状态，剩余预算给 tagline；
/// 2. 状态自然宽合计超过可用宽度时，tagline 预算上限为 `max_width × 32%`，
///    状态按瀑布分配——短状态保留自然宽，剩余预算再平均分给仍超宽的状态，
///    循环直到稳定（结果保持原顺序）。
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
    let status_total = status_widths.iter().sum::<f32>();
    let total = natural_tag + gaps + status_total;
    if total <= max_width {
        return (
            tagline.to_string(),
            statuses.iter().map(|s| (*s).to_string()).collect(),
        );
    }
    let status_budget = (max_width - gaps).max(0.0);
    let tag_budget = (status_budget - status_total).max(0.0);
    if tag_budget > 0.0 {
        // 仅 tagline 超宽：所有状态原样保留，tagline 只吃剩余预算。
        let tag_out = ellipsize(tagline, natural_tag.min(tag_budget), tagline_size);
        return (tag_out, statuses.iter().map(|s| (*s).to_string()).collect());
    }
    // 状态自然宽本身已耗尽可用宽度：tagline 至多占 32%，其余预算按瀑布分配。
    let tag_budget = natural_tag.min((max_width * 0.32).max(0.0));
    let tag_out = ellipsize(tagline, tag_budget, tagline_size);
    let mut remaining = (max_width - estimate_text_width(&tag_out, tagline_size) - gaps).max(0.0);
    let mut caps: Vec<Option<f32>> = vec![None; statuses.len()];
    loop {
        let unfixed = caps.iter().filter(|cap| cap.is_none()).count();
        if unfixed == 0 {
            break;
        }
        let share = remaining / unfixed as f32;
        let mut newly_fixed = false;
        for (i, &natural) in status_widths.iter().enumerate() {
            if caps[i].is_none() && natural <= share {
                caps[i] = Some(natural);
                remaining = (remaining - natural).max(0.0);
                newly_fixed = true;
            }
        }
        if !newly_fixed {
            for cap in &mut caps {
                if cap.is_none() {
                    *cap = Some(share);
                }
            }
            break;
        }
    }
    let out = statuses
        .iter()
        .zip(caps)
        .map(|(s, cap)| ellipsize(s, cap.unwrap_or(0.0), status_size))
        .collect();
    (tag_out, out)
}

/// 底部状态行宽度预算：优先保留右侧状态文本，超宽时截断左侧诊断文本。
/// 左侧最多保留 `50%`（较短时只为实际宽度让位），因此左短右长时右侧可
/// 占用超过 `50%` 的预算；先按 `max - 左侧保留 - 4` 给右侧，再以剩余
/// 宽度截断左侧。
fn fit_footer(left: &str, right: &str, max_width: f32, size: f32) -> (String, String) {
    let lw = estimate_text_width(left, size);
    let rw = estimate_text_width(right, size);
    if lw + rw <= max_width {
        return (left.to_string(), right.to_string());
    }
    let left_reserved = lw.min((max_width * 0.5).max(0.0));
    let right_budget = (max_width - left_reserved - 4.0).max(0.0);
    let right_out = ellipsize(right, rw.min(right_budget), size);
    let rw_used = estimate_text_width(&right_out, size);
    let left_budget = (max_width - rw_used - 4.0).max(0.0);
    let left_out = ellipsize(left, left_budget, size);
    (left_out, right_out)
}

/// 运行态地址卡片展示：超宽时保留 `:port` 后缀并省略主机部分（IPv6 保留方括号）。
fn fit_listen_addr(ip: &str, port: u32, max_width: f32, size: f32) -> String {
    let port = u16::try_from(port).unwrap_or(0);
    let full = format_listen_addr(ip, u32::from(port));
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

    /// 由内嵌语言表推导语言列表，避免测试硬编码遗漏新增语言。
    fn langs() -> Vec<&'static str> {
        i18n::embedded_codes()
    }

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

    /// 恢复原版（7d9bb87）视觉刻度；基础布局总高 ≈259.4 ≤ 262，
    /// 且基础列不包含任何常驻提示高度（提示只以浮层出现）。
    #[test]
    fn layout_budget_matches_original_scale_and_fits_fixed_window() {
        assert_eq!(WINDOW_WIDTH, 320.0);
        assert_eq!(WINDOW_HEIGHT, 290.0);
        assert_eq!(PAGE_PADDING, 14.0);
        assert_eq!(CONTENT_WIDTH, 292.0);
        assert_eq!(CONTENT_HEIGHT, 262.0);

        assert_eq!(TAGLINE_SIZE, 20.0);
        assert_eq!(STATUS_SIZE, 11.0);
        assert_eq!(TOP_ROW_GAP, 8.0);
        assert_eq!(TOP_ROW_HEIGHT, 26.0);
        assert_eq!(CARD_PADDING, 10.0);
        assert_eq!(ADDRESS_LABEL_SIZE, 14.0);
        assert_eq!(ADDRESS_LABEL_GAP, 4.0);
        assert_eq!(ADDRESS_FIELD_HEIGHT, 32.0);
        assert_eq!(STATS_LABEL_SIZE, 12.0);
        assert_eq!(STATS_VALUE_GAP, 2.0);
        assert_eq!(STATS_VALUE_SIZE, 22.0);
        assert_eq!(STATS_BAR_GAP, 6.0);
        assert_eq!(STATS_BAR_HEIGHT, 3.0);
        assert_eq!(BUTTON_HEIGHT, 34.0);
        assert_eq!(BUTTON_FONT_SIZE, 16.0);
        assert_eq!(BUTTON_GAP, 8.0);
        assert_eq!(BUTTON_PADDING_X, 6.0);
        assert_eq!(FOOTER_FONT_SIZE, 10.0);
        assert_eq!(FOOTER_HEIGHT, 13.0);
        assert_eq!(SECTION_GAP, 8.0);
        assert_eq!(STATS_TO_BUTTONS_GAP, 15.0);
        assert_eq!(BUTTONS_TO_FOOTER_GAP, 6.0);

        // 卡片高度由恢复后的字号/内边距推导。
        assert!((ADDRESS_CARD_HEIGHT - 74.2).abs() < 0.01);
        assert!((STATS_CARD_HEIGHT - 75.2).abs() < 0.01);

        // 基础列 = 顶行 + 间隔 + 地址卡 + 间隔 + 统计卡 + 间隔 + 按钮 + 间隔 + 底栏。
        // 其中不含任何提示高度：无提示时就是原版视觉，不会出现空行。
        let expected_base = TOP_ROW_HEIGHT
            + SECTION_GAP
            + ADDRESS_CARD_HEIGHT
            + SECTION_GAP
            + STATS_CARD_HEIGHT
            + STATS_TO_BUTTONS_GAP
            + BUTTON_HEIGHT
            + BUTTONS_TO_FOOTER_GAP
            + FOOTER_HEIGHT;
        assert!((expected_base - 259.4).abs() < 0.01);
        assert!(
            (LAYOUT_TOTAL_HEIGHT - 259.4).abs() < 0.01,
            "基础布局总高 {} != 259.4",
            LAYOUT_TOTAL_HEIGHT
        );
        let layout_total = LAYOUT_TOTAL_HEIGHT;
        assert!(layout_total <= CONTENT_HEIGHT + 0.01);
        let margin = CONTENT_HEIGHT - layout_total;
        assert!(margin >= 2.0, "布局余量过小: {margin}");
        assert!((margin - 2.6).abs() < 0.02, "余量应约 2.6px，实际 {margin}");
    }

    /// 提示浮层几何：从统计卡顶部开始、固定与统计卡同高，
    /// 正好覆盖无交互统计卡区域，不覆盖顶行/地址输入卡/按钮/底栏。
    #[test]
    fn notice_overlay_geometry_covers_stats_without_blocking_controls() {
        assert_eq!(NOTICE_FONT_SIZE, 11.0);
        assert_eq!(NOTICE_MAX_LINES, 4.0);
        assert_eq!(NOTICE_PADDING_Y, 6.0);
        assert_eq!(NOTICE_PADDING_X, 8.0);
        assert_eq!(NOTICE_SCROLLBAR_WIDTH, 4.0);
        assert_eq!(NOTICE_SCROLLBAR_SPACING, 4.0);
        assert!((NOTICE_TEXT_WIDTH - 276.0).abs() < 0.001);
        assert!((NOTICE_SCROLL_TEXT_WIDTH - 268.0).abs() < 0.001);
        assert!(
            (NOTICE_SCROLL_TEXT_WIDTH
                - (CONTENT_WIDTH
                    - NOTICE_PADDING_X * 2.0
                    - NOTICE_SCROLLBAR_WIDTH
                    - NOTICE_SCROLLBAR_SPACING))
                .abs()
                < 0.001
        );

        let stats_top = TOP_ROW_HEIGHT + SECTION_GAP + ADDRESS_CARD_HEIGHT + SECTION_GAP;
        assert!((NOTICE_OVERLAY_TOP - 116.2).abs() < 0.01);
        assert!((NOTICE_OVERLAY_TOP - stats_top).abs() < 0.001);
        assert!((NOTICE_OVERLAY_MAX_HEIGHT - 75.2).abs() < 0.01);
        assert!((NOTICE_OVERLAY_MAX_HEIGHT - STATS_CARD_HEIGHT).abs() < 0.001);
        assert!((NOTICE_CONTENT_HEIGHT - 63.2).abs() < 0.01);
        assert!(
            (NOTICE_CONTENT_HEIGHT - (NOTICE_OVERLAY_MAX_HEIGHT - NOTICE_PADDING_Y * 2.0)).abs()
                < 0.001
        );
        assert!((NOTICE_OVERLAY_WINDOW_TOP - (PAGE_PADDING + NOTICE_OVERLAY_TOP)).abs() < 0.001);
        // 统计卡底部 == 浮层底部；再往下是 15px 间隔和按钮行。
        let stats_bottom = stats_top + STATS_CARD_HEIGHT;
        let buttons_top = stats_bottom + STATS_TO_BUTTONS_GAP;
        assert!((NOTICE_OVERLAY_TOP + NOTICE_OVERLAY_MAX_HEIGHT - stats_bottom).abs() < 0.001);
        assert!(
            NOTICE_OVERLAY_TOP + NOTICE_OVERLAY_MAX_HEIGHT <= CONTENT_HEIGHT
                && NOTICE_OVERLAY_WINDOW_TOP + NOTICE_OVERLAY_MAX_HEIGHT
                    < PAGE_PADDING + buttons_top
        );
        // 4 行文字（11×1.3×4 = 57.2）可完整落入内容区 63.2 并垂直居中，
        // 卡片固定 75.2 高（短文本不随内容变矮，底层统计卡已替换为等高空位）。
        let four_line_text = NOTICE_FONT_SIZE * LINE_HEIGHT_FACTOR * NOTICE_MAX_LINES;
        assert!((four_line_text - 57.2).abs() < 0.01);
        assert!(four_line_text <= NOTICE_CONTENT_HEIGHT + 0.01);
        assert!(four_line_text + NOTICE_PADDING_Y * 2.0 <= NOTICE_OVERLAY_MAX_HEIGHT + 0.01);
    }

    /// 提示行数估算：空串 0 行、短提示 1 行、真实 firewall_failed 模板不滚动、
    /// 超长文本 >4 行触发滚动、`\n` 多行计数正确，且与估算文字宽度一致。
    #[test]
    fn notice_line_estimation_matches_width_and_scroll_threshold() {
        let width = NOTICE_TEXT_WIDTH;
        let size = NOTICE_FONT_SIZE;
        assert_eq!(estimate_wrapped_lines("", width, size), 0);
        assert_eq!(estimate_wrapped_lines("Access is denied.", width, size), 1);
        assert_eq!(
            estimate_wrapped_lines("正在应用防火墙规则…", width, size),
            1
        );
        assert!(!notice_needs_scroll("正在应用防火墙规则…"));
        assert!(!notice_needs_scroll("Access is denied."));

        // 真实 firewall_failed 长错误（三语均为真实模板 + 典型端口/系统错误）：
        // 多行但 ≤ 4 行，直接完整显示，不出现滚动条。
        for code in langs() {
            let msg = fill_template(
                code,
                "notice.firewall_failed",
                &[
                    ("port", "44044"),
                    ("old_port", "44043"),
                    ("err", "Access is denied."),
                ],
            );
            let lines = estimate_wrapped_lines(&msg, width, size);
            assert!(
                (2..=NOTICE_MAX_LINES as usize).contains(&lines),
                "{code}: firewall_failed 应 2..=4 行，实际 {lines}: {msg}"
            );
            assert!(!notice_needs_scroll(&msg), "{code}: 不应滚动: {msg}");
            // 正常文案在固定高度卡片内不滚动，估算高度必须 ≤ 内容区 63.2。
            let est_height = lines as f32 * NOTICE_FONT_SIZE * LINE_HEIGHT_FACTOR;
            assert!(
                est_height <= NOTICE_CONTENT_HEIGHT + 0.01,
                "{code}: 估算高度 {est_height:.1} 超出内容区 {NOTICE_CONTENT_HEIGHT}"
            );
        }

        // 弯引号/破折号等符号在 YaHei 下接近 1em：旧 0.70 回退会少算 1–2 行；
        // 新估算必须不少于实际（5/6 行）并触发内部滚动。
        let curly = "The file “udp2cal.exe” — ".repeat(8);
        let curly_lines = estimate_wrapped_lines(&curly, width, size);
        assert!(
            curly_lines >= 5,
            "弯引号/破折号串应至少估算 5 行，实际 {curly_lines}"
        );
        assert!(notice_needs_scroll(&curly));

        let dashes = "The “a”—“b”—“c”—".repeat(8);
        let dash_lines = estimate_wrapped_lines(&dashes, width, size);
        assert!(
            dash_lines >= 6,
            "多弯引号/破折号串应至少估算 6 行，实际 {dash_lines}"
        );
        assert!(notice_needs_scroll(&dashes));

        // 明确超长文本 >4 行，必须切换到滚动模式而不是截断。
        let long = "无法为端口 44044 添加防火墙规则，仍使用原端口 44043；".repeat(6);
        let long_lines = estimate_wrapped_lines(&long, width, size);
        assert!(long_lines > NOTICE_MAX_LINES as usize);
        assert!(notice_needs_scroll(&long));

        // `\n` 分段：每个段至少 1 行，空行也占 1 行。
        assert_eq!(
            estimate_wrapped_lines("第一行\n第二行\n第三行", width, size),
            3
        );
        assert_eq!(estimate_wrapped_lines("a\n\nb", width, size), 3);
        assert_eq!(estimate_wrapped_lines("a\n", width, size), 2);

        // 折行估算与文字宽度一致：无空格长词按字符贪心折断。
        // M 宽 0.98×11 = 10.78，276 / 10.78 = 25.6 → 每行 25 个。
        let m_width = estimate_char_width('M', size);
        let capacity = (width / m_width).floor() as usize;
        assert_eq!(capacity, 25);
        assert_eq!(
            estimate_wrapped_lines(&"M".repeat(capacity * 4), width, size),
            4
        );
        assert_eq!(
            estimate_wrapped_lines(&"M".repeat(capacity * 4 + 1), width, size),
            5
        );
        assert!(notice_needs_scroll(&"M".repeat(capacity * 4 + 1)));

        // 单词边界：两个单词 + 空格放得下 1 行、放不下 2 行。
        let word12 = "M".repeat(12);
        let word13 = "M".repeat(13);
        let space = estimate_char_width(' ', size);
        assert!(estimate_text_width(&word12, size) * 2.0 + space <= width);
        assert!(estimate_text_width(&word13, size) * 2.0 + space > width);
        assert_eq!(
            estimate_wrapped_lines(&format!("{word12} {word12}"), width, size),
            1
        );
        assert_eq!(
            estimate_wrapped_lines(&format!("{word13} {word13}"), width, size),
            2
        );
    }

    /// 顶行（tagline + 连接状态 + VB-Cable 状态，不再含 P2P 状态）三语所有组合
    /// 均原样显示、不省略，且估算宽 ≤ 292px。
    #[test]
    fn top_row_fits_all_languages_without_ellipsis() {
        for code in langs() {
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
            for st in &statuses {
                for vb in &vbs {
                    let (tag_out, out) = fit_top_row(
                        &tagline,
                        &[st.as_str(), vb.as_str()],
                        CONTENT_WIDTH,
                        TAGLINE_SIZE,
                        STATUS_SIZE,
                        TOP_ROW_GAP,
                    );
                    assert_eq!(tag_out, tagline, "{code}: tagline 被截断");
                    assert_eq!(
                        out,
                        vec![st.clone(), vb.clone()],
                        "{code}: 顶行状态被截断 ({st}|{vb})"
                    );
                    let total = estimate_text_width(&tag_out, TAGLINE_SIZE)
                        + out
                            .iter()
                            .map(|s| estimate_text_width(s, STATUS_SIZE))
                            .sum::<f32>()
                        + TOP_ROW_GAP;
                    assert!(
                        total <= CONTENT_WIDTH + 0.01,
                        "{code}: 顶行超宽 {total:.1}px > {CONTENT_WIDTH}px ({st}|{vb})"
                    );
                }
            }
        }
    }

    /// 底栏三语所有真实最坏组合（未启动空右侧、广播地址 + P2P 占用/可被发现、
    /// 已连接延迟 + 反向开/关）均原样显示不省略，且估算宽 ≤ 292px。
    #[test]
    fn footer_real_combinations_fit_all_languages_without_ellipsis() {
        for code in langs() {
            let broadcast = fill_template(code, "footer.broadcast_addr", &[("port", "44044")]);
            let latency = fill_template(
                code,
                "footer.latency",
                &[("ms", "120"), ("dropped", "0"), ("underrun", "0")],
            );
            let p2p_busy = text(code, "status.p2p_busy");
            let discoverable = text(code, "footer.discoverable");
            let reverse_on = text(code, "footer.reverse_on");
            let reverse_off = text(code, "footer.reverse_off");
            let cases: [(&str, &str); 5] = [
                (broadcast.as_str(), ""),
                (broadcast.as_str(), p2p_busy.as_str()),
                (broadcast.as_str(), discoverable.as_str()),
                (latency.as_str(), reverse_on.as_str()),
                (latency.as_str(), reverse_off.as_str()),
            ];
            for (left, right) in cases {
                let (left_out, right_out) =
                    fit_footer(left, right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
                assert_eq!(left_out, left, "{code}: 底栏左侧被省略 ({left} | {right})");
                assert_eq!(
                    right_out, right,
                    "{code}: 底栏右侧被省略 ({left} | {right})"
                );
                let total = estimate_text_width(&left_out, FOOTER_FONT_SIZE)
                    + estimate_text_width(&right_out, FOOTER_FONT_SIZE);
                assert!(
                    total <= CONTENT_WIDTH + 0.01,
                    "{code}: 底栏超宽 {total:.1} ({left_out} | {right_out})"
                );
            }
        }
        // 已知最坏正常组合（ja 广播地址 + ● 検出可能）估算 287px，仍留 5px 余量。
        let ja_left = fill_template("ja-JP", "footer.broadcast_addr", &[("port", "44044")]);
        let ja_right = text("ja-JP", "footer.discoverable");
        let ja_total = estimate_text_width(&ja_left, FOOTER_FONT_SIZE)
            + estimate_text_width(&ja_right, FOOTER_FONT_SIZE);
        assert!(ja_total <= CONTENT_WIDTH, "ja 最坏组合 {ja_total:.1} > 292");
        assert!(ja_total >= 280.0, "ja 最坏组合估算异常偏低 {ja_total:.1}");
    }

    /// 极端延迟数值 + 右侧状态：右侧状态必须保留，左侧超宽时带省略号截断，
    /// 截断后仍 ≤ 292px；英文极端组合确实超出 292px，覆盖截断路径。
    #[test]
    fn footer_extreme_latency_ellipsizes_without_dropping_right_status() {
        for code in langs() {
            let left = fill_template(
                code,
                "footer.latency",
                &[("ms", "999"), ("dropped", "12.3k"), ("underrun", "1.0M")],
            );
            for right_key in ["footer.reverse_on", "footer.reverse_off"] {
                let right = text(code, right_key);
                let (left_out, right_out) =
                    fit_footer(&left, &right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
                assert_eq!(right_out, right, "{code}/{right_key}: 右侧状态不应被截断");
                let total = estimate_text_width(&left_out, FOOTER_FONT_SIZE)
                    + estimate_text_width(&right_out, FOOTER_FONT_SIZE);
                assert!(
                    total <= CONTENT_WIDTH + 0.01,
                    "{code}/{right_key}: 截断后仍超宽 {total:.1} ({left_out} | {right_out})"
                );
                if left_out != left {
                    assert!(
                        left_out.ends_with('…'),
                        "{code}/{right_key}: 截断必须追加省略号: {left_out}"
                    );
                }
            }
        }

        let en_left = fill_template(
            "en-US",
            "footer.latency",
            &[("ms", "999"), ("dropped", "12.3k"), ("underrun", "1.0M")],
        );
        let en_right = text("en-US", "footer.reverse_on");
        let raw = estimate_text_width(&en_left, FOOTER_FONT_SIZE)
            + estimate_text_width(&en_right, FOOTER_FONT_SIZE);
        assert!(raw > CONTENT_WIDTH, "英文极端延迟组合应超宽，实际 {raw:.1}");
        let (left_out, right_out) =
            fit_footer(&en_left, &en_right, CONTENT_WIDTH, FOOTER_FONT_SIZE);
        assert!(left_out.ends_with('…'), "超宽左侧应省略: {left_out}");
        assert_eq!(right_out, en_right);
    }

    /// 按钮文字预算：恢复 16px 字号，按钮内宽 80px；三语标签不折行、不溢出。
    #[test]
    fn button_labels_fit_budget() {
        assert!((BUTTON_TEXT_WIDTH - 80.0).abs() < 0.01);
        for code in langs() {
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

    /// 运行态地址：IPv4/IPv6/hostname 格式化正确；14px 下最长合法 IPv6 完整显示，
    /// 极端超长主机名与受限宽度下的 IPv6 仍按预算省略且保留端口/方括号。
    #[test]
    fn listen_addr_formats_ipv6_with_brackets_and_fits() {
        assert!((CARD_INNER_WIDTH - 272.0).abs() < 0.001);
        assert_eq!(format_listen_addr("0.0.0.0", 44044), "0.0.0.0:44044");
        assert_eq!(format_listen_addr("127.0.0.1", 44044), "127.0.0.1:44044");
        assert_eq!(format_listen_addr("::1", 44044), "[::1]:44044");
        assert_eq!(format_listen_addr("fe80::1", 44044), "[fe80::1]:44044");
        assert_eq!(format_listen_addr("localhost", 44044), "localhost:44044");

        for (ip, expected) in [
            ("0.0.0.0", "0.0.0.0:44044"),
            ("127.0.0.1", "127.0.0.1:44044"),
            ("::1", "[::1]:44044"),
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

        // 合法 IPv6 最长为 8 组 ffff（39 字符）：14px 下约 236px，272px 内完整显示。
        let long_ip = "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff";
        let full = format_listen_addr(long_ip, 44044);
        assert_eq!(full, "[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:44044");
        let fitted = fit_listen_addr(long_ip, 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE);
        assert_eq!(fitted, full, "最长合法 IPv6 应完整显示");

        // 预算更窄时 IPv6 走省略分支：保留方括号与端口，不超宽。
        let narrow = fit_listen_addr(long_ip, 44044, 150.0, ADDRESS_LABEL_SIZE);
        assert!(
            narrow.starts_with('[') && narrow.ends_with("]:44044"),
            "{narrow}"
        );
        assert!(narrow.contains('…'), "受限宽度下长 IPv6 应省略: {narrow}");
        assert!(estimate_text_width(&narrow, ADDRESS_LABEL_SIZE) <= 150.01);

        // 超长主机名（非 IP）：省略主机部分，保留 :port，不超宽。
        let long_host = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW.example";
        let fitted_host = fit_listen_addr(long_host, 44044, CARD_INNER_WIDTH, ADDRESS_LABEL_SIZE);
        assert!(fitted_host.ends_with(":44044"), "{fitted_host}");
        assert!(fitted_host.contains('…'), "长主机名应省略: {fitted_host}");
        assert!(
            estimate_text_width(&fitted_host, ADDRESS_LABEL_SIZE) <= CARD_INNER_WIDTH + 0.01,
            "长主机名地址仍超宽: {fitted_host}"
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

    /// 单字符估算必须是 Microsoft YaHei 实测 advance 的保守上界（≥ 实测），
    /// 且不过度保守（≤ 实测×1.10）；`●`/`·`/`…` 不得再被当成宽字符 1em。
    #[test]
    fn estimate_char_width_matches_measured_yahei_advances() {
        let size = 100.0;
        // 实测 em（msyh.ttc，PIL ImageFont.getlength，1000px 字号 / 1000）。
        let measured: [(char, f32); 22] = [
            (' ', 0.296),
            ('0', 0.586),
            ('i', 0.266),
            ('f', 0.347),
            ('m', 0.937),
            ('w', 0.790),
            ('M', 0.977),
            ('O', 0.815),
            ('N', 0.813),
            ('Q', 0.815),
            ('W', 1.018),
            ('u', 0.616),
            ('q', 0.640),
            ('p', 0.639),
            ('o', 0.636),
            ('·', 0.241),
            ('…', 0.813),
            ('●', 0.652),
            ('○', 0.604),
            ('一', 1.000),
            ('あ', 1.000),
            ('：', 1.000),
        ];
        for (ch, em) in measured {
            let actual = em * size;
            let est = estimate_char_width(ch, size);
            assert!(est + 0.001 >= actual, "{ch:?} 估算 {est} 低于实测 {actual}");
            assert!(
                est <= actual * 1.10 + 0.001,
                "{ch:?} 估算 {est} 过度保守（实测 {actual}）"
            );
        }
        assert!(estimate_char_width('●', 100.0) < 70.0);
        assert!(estimate_char_width('·', 100.0) < 30.0);
        assert!(estimate_char_width('…', 100.0) < 90.0);
        assert!(estimate_char_width(' ', 100.0) <= 32.0);
    }

    /// 显式符号表必须是 PIL 实测的保守上界（≥ 实测）且不过度保守（≤ 实测×1.12）；
    /// 未列出且非宽字符的回退提高到 ≥1.10em 保守上界，不再低估。
    #[test]
    fn symbol_width_table_covers_measured_yahei_advances() {
        let size = 100.0;
        // 实测 em（msyh.ttc，PIL ImageFont.getlength，1000px 字号 / 1000）。
        let measured: [(char, f32); 36] = [
            ('\u{2013}', 0.540),
            ('\u{2014}', 1.080),
            ('\u{2018}', 1.000),
            ('\u{2019}', 1.000),
            ('\u{201C}', 1.000),
            ('\u{201D}', 1.000),
            ('\u{201A}', 0.500),
            ('\u{201B}', 0.255),
            ('\u{201E}', 0.500),
            ('\u{201F}', 0.697),
            ('\u{2012}', 0.697),
            ('\u{2015}', 0.448),
            ('\u{00A9}', 0.959),
            ('\u{00AE}', 0.959),
            ('\u{2122}', 0.834),
            ('\u{00B0}', 0.408),
            ('\u{00B1}', 0.742),
            ('\u{00D7}', 0.742),
            ('\u{00F7}', 0.742),
            ('\u{2264}', 0.742),
            ('\u{2265}', 0.742),
            ('\u{2260}', 0.742),
            ('\u{2212}', 0.742),
            ('\u{221E}', 0.882),
            ('\u{03A9}', 0.817),
            ('\u{2605}', 0.816),
            ('\u{2022}', 0.439),
            ('\u{00A7}', 0.488),
            ('\u{00B5}', 0.629),
            ('\u{20AC}', 0.587),
            ('\u{00A3}', 0.586),
            ('\u{00A5}', 0.586),
            ('\u{00AB}', 0.556),
            ('\u{00BB}', 0.556),
            ('\u{2030}', 1.313),
            ('\u{2116}', 1.222),
        ];
        for (ch, em) in measured {
            let actual = em * size;
            let est = estimate_char_width(ch, size);
            assert!(est + 0.001 >= actual, "{ch:?} 估算 {est} 低于实测 {actual}");
            assert!(
                est <= actual * 1.12 + 0.001,
                "{ch:?} 估算 {est} 过度保守（实测 {actual}）"
            );
        }
        // 未列出的非宽字符：回退保守上界 ≥ 1.10em。
        for ch in ['♠', '♣', '⌘', '☺', '✓'] {
            assert!(!is_wide_char(ch), "{ch:?} 不应落入宽字符分支");
            let est = estimate_char_width(ch, size);
            assert!(est >= 110.0, "{ch:?} 回退估算 {est} 低于保守上界 1.10em");
        }
        assert!((char_width_factor('♠') - 1.15).abs() < 0.001);
        // 宽字符保持 1.01em，不因回退上调而变宽。
        assert!((char_width_factor('一') - 1.01).abs() < 0.001);
    }

    /// 整串估算同样落在实测值的 [1.0, 1.10] 倍区间内（硬编码 PIL 实测像素宽）。
    #[test]
    fn estimate_text_width_matches_measured_yahei_strings() {
        let samples: [(&str, f32, f32); 17] = [
            ("ENJOY ME", 20.0, 100.20),
            ("● Stopped", 11.0, 55.32),
            ("● Connected", 11.0, 67.65),
            ("● No VB-Cable", 11.0, 78.54),
            ("● 已连接", 11.0, 43.45),
            ("● VB-Cable 未安装", 11.0, 95.59),
            ("Broadcast address: 255.255.255.255:44044", 10.0, 202.50),
            ("广播地址: 255.255.255.255:44044", 10.0, 155.30),
            (
                "ブロードキャストアドレス: 255.255.255.255:44044",
                10.0,
                235.30,
            ),
            ("● Discoverable", 10.0, 70.80),
            ("● 検出可能", 10.0, 49.50),
            ("Latency 120ms · Dropped 0 · Underruns 0", 10.0, 198.90),
            ("延迟 120ms · 丢样 0 · 欠载 0", 10.0, 129.30),
            ("● Reverse on", 10.0, 62.30),
            ("● 反向串流已启用", 10.0, 79.50),
            ("Autostart", 16.0, 71.57),
            ("[fe80::1]:44044", 14.0, 98.28),
        ];
        for (sample, size, measured) in samples {
            let est = estimate_text_width(sample, size);
            assert!(
                est + 0.01 >= measured,
                "{sample:?} @{size}: 估算 {est:.2} 低于实测 {measured:.2}"
            );
            assert!(
                est <= measured * 1.10 + 0.01,
                "{sample:?} @{size}: 估算 {est:.2} 超过实测×1.10（{measured:.2}）"
            );
        }
    }

    /// 合成大写宽字母最坏组合：必须真的超宽；状态自然宽合计仍放得下时
    /// 按需求优先完整保留状态，仅截断 tagline，合计不超预算。
    #[test]
    fn synthetic_wide_uppercase_text_is_truncated_within_budget() {
        let tagline = "WWWWWWWWWW MMMMMM";
        let statuses = ["● WWWWWWWWWW", "● MMMMMMMMMM"];
        let gaps = TOP_ROW_GAP * (statuses.len() - 1) as f32;
        let status_total = statuses
            .iter()
            .map(|s| estimate_text_width(s, STATUS_SIZE))
            .sum::<f32>();
        let natural = estimate_text_width(tagline, TAGLINE_SIZE) + gaps + status_total;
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
        assert_eq!(
            out,
            statuses.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "状态自然宽合计在预算内时应完整保留: {out:?}"
        );
        let fitted = estimate_text_width(&tag_out, TAGLINE_SIZE) + gaps + status_total;
        assert!(
            fitted <= CONTENT_WIDTH + 0.01,
            "截断后顶行仍超宽 {fitted:.1} > {CONTENT_WIDTH}: {tag_out} | {out:?}"
        );
        let tag_budget = (CONTENT_WIDTH - gaps - status_total).max(0.0);
        assert!(
            estimate_text_width(&tag_out, TAGLINE_SIZE) <= tag_budget + 0.01,
            "tagline 超出剩余预算: {tag_out}"
        );
    }

    /// 顶行仅略超宽（1px）：需求优先，所有状态保持完整，只截 tagline，
    /// 不再把 tagline 压到 32% 而浪费短状态预算。
    #[test]
    fn fit_top_row_slight_overflow_only_trims_tagline() {
        let tagline = "ENJOY ME";
        let statuses = ["● Stopped", "● VB-Cable"];
        let natural_tag = estimate_text_width(tagline, TAGLINE_SIZE);
        let status_total = statuses
            .iter()
            .map(|s| estimate_text_width(s, STATUS_SIZE))
            .sum::<f32>();
        let gaps = TOP_ROW_GAP * (statuses.len() - 1) as f32;
        let max_width = natural_tag + gaps + status_total - 1.0;
        let (tag_out, out) = fit_top_row(
            tagline,
            &statuses,
            max_width,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );
        assert_eq!(
            out,
            statuses.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "略超宽时状态必须全部完整保留"
        );
        let expected_tag = ellipsize(tagline, natural_tag - 1.0, TAGLINE_SIZE);
        assert_eq!(tag_out, expected_tag, "tagline 只应少 1px 预算");
        assert!(tag_out.ends_with('…'));
        assert!(
            estimate_text_width(&tag_out, TAGLINE_SIZE) > max_width * 0.32 + 1.0,
            "tagline 不应被压到 32% 上限: {}",
            tag_out
        );
        let fitted = estimate_text_width(&tag_out, TAGLINE_SIZE) + gaps + status_total;
        assert!(fitted <= max_width + 0.01);
    }

    /// 状态自然宽合计超过可用宽度：tagline 至多占 32%，短状态完整保留，
    /// 剩余预算集中给长状态（与旧版所有状态平均分配的预算不同）。
    #[test]
    fn fit_top_row_waterfills_status_budget_after_keeping_short_status() {
        let tagline = "ENJOY ME";
        let short = "● Stopped";
        let long = format!("● {}", "W".repeat(40));
        let statuses = [short, long.as_str()];
        let (tag_out, out) = fit_top_row(
            tagline,
            &statuses,
            CONTENT_WIDTH,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );
        assert!(tag_out.ends_with('…'), "tagline 应截断: {tag_out}");
        let tag_width = estimate_text_width(&tag_out, TAGLINE_SIZE);
        assert!(
            tag_width <= CONTENT_WIDTH * 0.32 + 0.01,
            "tagline 应 ≤32% 预算: {tag_width} ({tag_out})"
        );
        assert_eq!(out[0], short, "短状态应完整保留");
        let remaining = CONTENT_WIDTH - tag_width - TOP_ROW_GAP;
        let share = remaining / 2.0;
        let short_width = estimate_text_width(short, STATUS_SIZE);
        assert!(short_width <= share, "测试前提：短状态自然宽 ≤ 均分份额");
        let long_budget = remaining - short_width;
        let expected_long = ellipsize(&long, long_budget, STATUS_SIZE);
        assert_eq!(out[1], expected_long, "长状态应获得短状态剩余的全部预算");
        let long_width = estimate_text_width(&out[1], STATUS_SIZE);
        assert!(
            long_width > share + 0.01,
            "长状态预算应大于平均份额: {long_width} vs {share}"
        );
        let fitted = tag_width + TOP_ROW_GAP + short_width + long_width;
        assert!(fitted <= CONTENT_WIDTH + 0.01);

        // 两个状态都各自超过均分份额时，二者都截断且各占均分份额。
        let both = [long.as_str(), long.as_str()];
        let (tag_out, out) = fit_top_row(
            tagline,
            &both,
            CONTENT_WIDTH,
            TAGLINE_SIZE,
            STATUS_SIZE,
            TOP_ROW_GAP,
        );
        let share =
            (CONTENT_WIDTH - estimate_text_width(&tag_out, TAGLINE_SIZE) - TOP_ROW_GAP) / 2.0;
        assert_eq!(out[0], ellipsize(&long, share, STATUS_SIZE));
        assert_eq!(out[1], ellipsize(&long, share, STATUS_SIZE));
        assert!(out.iter().all(|s| s.ends_with('…')));
    }

    /// 合成大写宽字母底栏：左侧截断、右侧保留，合计不超预算。
    #[test]
    fn synthetic_wide_uppercase_footer_stays_within_budget() {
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
    }

    /// 底栏右侧不再被硬性限制在 50%：左短右长时右侧可用超过 50% 且左侧完整；
    /// 左长右短时右侧完整、左侧截断；极端总宽仍不超 max。
    #[test]
    fn fit_footer_right_budget_expands_when_left_is_short() {
        let size = FOOTER_FONT_SIZE;
        // 左 ≈88px、右 ≈206px、max 292：总宽超出，左侧短于 50% 只为实际宽度让位。
        let short_left = "M".repeat(9);
        let long_right = "M".repeat(21);
        let lw = estimate_text_width(&short_left, size);
        let rw = estimate_text_width(&long_right, size);
        assert!(lw + rw > CONTENT_WIDTH, "测试前提：组合需超宽");
        let (left_out, right_out) = fit_footer(&short_left, &long_right, CONTENT_WIDTH, size);
        assert_eq!(left_out, short_left, "左侧较短应保持完整");
        let right_budget = CONTENT_WIDTH - lw - 4.0;
        assert_eq!(
            right_out,
            ellipsize(&long_right, rw.min(right_budget), size),
            "右侧预算应为 max - 左侧实际宽 - 4"
        );
        let right_width = estimate_text_width(&right_out, size);
        assert!(
            right_width > CONTENT_WIDTH * 0.5,
            "左短右长时右侧应超过 50%: {right_width}"
        );
        assert!(estimate_text_width(&left_out, size) + right_width <= CONTENT_WIDTH + 0.01);

        // 左长右短：右侧完整保留，左侧截断。
        let long_left = "M".repeat(25);
        let short_right = "M".repeat(5);
        let (left_out, right_out) = fit_footer(&long_left, &short_right, CONTENT_WIDTH, size);
        assert_eq!(right_out, short_right, "右侧较短应完整保留");
        assert!(left_out.ends_with('…'), "超宽左侧应截断: {left_out}");
        let total = estimate_text_width(&left_out, size) + estimate_text_width(&right_out, size);
        assert!(total <= CONTENT_WIDTH + 0.01, "总宽应 ≤ max: {total}");

        // 两侧都超长：右侧按左侧保留 ≤50% 的预算截断，左侧再用剩余预算截断，
        // 总宽仍不超 max。
        let very_long = "M".repeat(40);
        let (left_out, right_out) = fit_footer(&very_long, &very_long, CONTENT_WIDTH, size);
        let total = estimate_text_width(&left_out, size) + estimate_text_width(&right_out, size);
        assert!(total <= CONTENT_WIDTH + 0.01, "极端组合仍超宽: {total}");
        assert!(left_out.ends_with('…') && right_out.ends_with('…'));
    }
}
