#include "mainwindow.h"
#include <QTimer>
#include "chatlabels.h"
#include <QShortcut>
#include "toolconfirmdialog.h"
#include "wrappingradio.h"
#include "questionotherchoice.h"
#include "chathistory.h"
#include "chatview.h"
#include "chatinput.h"
#include <QMimeData>
#include <QDragEnterEvent>
#include <QDragMoveEvent>
#include <QDragLeaveEvent>
#include <QDropEvent>
#include "chatworker.h"
#include "settingsdialog.h"
#include "tasksdialog.h"
#include "editchatdialog.h"
#include "bulkrename.h"
#include "chattitle.h"
#include "themehelper.h"
#include "iconhelper.h"
#include "statusdot.h"
#include <QTabBar>
#include <QStackedWidget>
#include <QToolButton>
#include "pengy_ffi.h"

#include <QSplitter>
#include <QVBoxLayout>
#include <QHBoxLayout>
#include <QPushButton>
#include <QJsonDocument>
#include <QJsonArray>
#include <QJsonObject>
#include <QMessageBox>
#include <QInputDialog>
#include <QLineEdit>
#include <QFile>
#include <QFileInfo>
#include <QMimeDatabase>
#include <QSysInfo>
#include <QMimeType>
#include <QCloseEvent>
#include <QScreen>
#include <QDateTime>
#include <QScrollArea>
#include <QGroupBox>
#include <QButtonGroup>
#include <QRadioButton>

namespace {

/// (human label, assistant label) for the chat role labels, from this node's
/// config. The label is the whole string the view draws -- no glyph is appended
/// by the view, so the emoji lives in the string and removing it is a settings
/// edit. {username} / {hostname} expand as they do in the system message;
/// displayName supplies {username} (empty = login name) and show_node_in_label
/// decides whether {hostname} becomes ' (host)' or nothing. Display-only:
/// nothing is written into a chat file, so existing chats need no migration.
QPair<QString, QString> chatIdentity(const QJsonObject& config) {
    const QString defaultUser = chatDefaultUserLabel();
    const QString defaultAssistant = chatDefaultAssistantLabel();

    // {username} is the login name, the same value the system prompt uses. There is
    // no separate display name: it would only ever fill a placeholder in the very
    // label field next to it, so a name is written into the label itself.
    QString human = qEnvironmentVariable("USER", qEnvironmentVariable("USERNAME", "You"));
    if (human.trimmed().isEmpty()) human = QStringLiteral("You");

    QString hostSlot;
    if (config["show_node_in_label"].toBool(true)) {
        QString hostname;
        QFile f("/etc/hostname");
        if (f.open(QIODevice::ReadOnly)) hostname = QString::fromUtf8(f.readAll()).trimmed();
        if (hostname.isEmpty()) hostname = QSysInfo::machineHostName();
        if (!hostname.isEmpty()) hostSlot = QStringLiteral(" (%1)").arg(hostname);
    }

    const auto expand = [&](const QString& tmpl, const QString& fallback) {
        QString use = chatLabelField(tmpl, fallback);
        use.replace("{username}", human).replace("{hostname}", hostSlot);
        return use.trimmed();
    };
    QString user = expand(config["user_label"].toString(), defaultUser);
    QString assistant = expand(config["assistant_label"].toString(), defaultAssistant);
    // A label that expands to nothing must not render a label-less transcript.
    if (user.isEmpty()) user = defaultUser;
    if (assistant.isEmpty()) assistant = defaultAssistant;
    return {user, assistant};
}

} // namespace

/// The window's geometry, stashed in settings.json as a base64 blob under
/// `window_geometry` (`QWidget::saveGeometry`'s own opaque format: size,
/// position, and the maximized/fullscreen flags, so a maximized window reopens
/// maximized). Config is the shared settings file, not QSettings, because all
/// three editions read and write it and a second store would be a second place
/// for a preference to hide. The Rust `Config` struct does not name the key --
/// `#[serde(flatten)] extra` carries it through every load/save unchanged, so
/// no core change is needed.
static const char* const kWindowGeometryKey = "window_geometry";

/// Read back a blob written by `saveGeometry`, or a null array when there is
/// none (first run) or it is not a string.
static QByteArray savedWindowGeometry(const QJsonObject& config) {
    const QJsonValue v = config.value(QLatin1String(kWindowGeometryKey));
    if (!v.isString()) return QByteArray();
    return QByteArray::fromBase64(v.toString().toLatin1());
}

/// The local wall-clock stamp written onto a message as it is created, in the
/// same format as the Rust core's `chat_manager::now_ts` and `Chat::created_at`
/// ("YYYY-MM-DDTHH:MM:SS"). Kept local rather than fetched over FFI because it
/// is a display string the view parses back, not protocol data -- and because
/// it must be identical whichever edition wrote the message.
static QString localTimestamp() {
    return QDateTime::currentDateTime().toString(QStringLiteral("yyyy-MM-ddTHH:mm:ss"));
}

MainWindow::MainWindow(QWidget* parent) : QMainWindow(parent) {
    // Load config
    char* cfgJson = pengy_config_load();
    QJsonDocument cfgDoc = QJsonDocument::fromJson(QByteArray(cfgJson));
    m_config = cfgDoc.object();
    pengy_free(cfgJson);

    m_runtimeUiScale = m_config["ui_scale"].toInt(100);

    setupUi();
    applyTheme();

    // Attached text is paid for in context, so the per-file budget follows the
    // context window configured for the model in play (config comes from the
    // Rust core as JSON: model, context_window, context_windows).
    qulonglong window = m_config["context_windows"].toObject()
                            .value(m_config["model"].toString()).toVariant().toULongLong();
    if (!window) window = m_config["context_window"].toVariant().toULongLong();
    updateLlmClient();
    loadChatList();
    refreshModelCombo();

    // Poll for sudo password requests from any tab's worker
    m_confirmTimer = new QTimer(this);
    m_confirmTimer->setInterval(100);
    connect(m_confirmTimer, &QTimer::timeout, this, &MainWindow::pollToolConfirmation);

    // Reopen where the window was left. After setupUi() (so the resize() there is
    // overridden) but before show() (Qt's documented order). restoreGeometry also
    // puts a window back on the available screen if the display it was saved on
    // is gone, so no check of our own is wanted here.
    const QByteArray geometry = savedWindowGeometry(m_config);
    if (!geometry.isEmpty())
        restoreGeometry(geometry);

    // Restore open tabs from config, or create initial chat
    QJsonArray openArr = m_config["open_tabs"].toArray();
    if (!openArr.isEmpty()) {
        for (const QJsonValue& v : openArr) {
            QString cid = v.toString();
            if (cid.isEmpty()) continue;
            char* json = pengy_chat_get(cid.toUtf8().constData());
            if (json) {
                QJsonObject chat = QJsonDocument::fromJson(QByteArray(json)).object();
                pengy_free(json);
                addTab(chat, (cid == openArr.last().toString()));
            }
        }
    }

    if (m_openTabs.isEmpty()) {
        if (m_chats.isEmpty())
            createNewChat();
        else
            loadIntoNewTab(m_chats[0].toObject()["id"].toString());
    }
}

// ── UI setup ──────────────────────────────────────────────────────

void MainWindow::setupUi() {
    setWindowTitle("Pengy 🐧");
    resize(1100, 700);

    auto* central = new QWidget;
    setCentralWidget(central);
    auto* mainLayout = new QHBoxLayout(central);
    mainLayout->setSpacing(0);
    mainLayout->setContentsMargins(0, 0, 0, 0);

    // Left sidebar
    auto* leftSplitter = new QSplitter(Qt::Vertical);
    m_chatHistory = new ChatHistoryWidget;
    m_chatHistory->setStatusDotStyle(m_config["status_dot_style"].toString("circle"));
    connect(m_chatHistory, &ChatHistoryWidget::chatSelected, this, &MainWindow::loadChat);
    connect(m_chatHistory, &ChatHistoryWidget::newChatRequested, this, &MainWindow::createNewChat);
    connect(m_chatHistory, &ChatHistoryWidget::settingsRequested, this, &MainWindow::openSettings);
    connect(m_chatHistory, &ChatHistoryWidget::tasksRequested, this, &MainWindow::openTasks);
    connect(m_chatHistory, &ChatHistoryWidget::deleteRequested, this, &MainWindow::deleteChat);
    connect(m_chatHistory, &ChatHistoryWidget::editRequested, this, &MainWindow::editChat);
    connect(m_chatHistory, &ChatHistoryWidget::searchHitSelected, this, &MainWindow::onSearchHitSelected);
    for (const QKeySequence& keys : {QKeySequence("Ctrl+K"), QKeySequence("Ctrl+Shift+F")}) {
        auto* shortcut = new QShortcut(keys, this);
        connect(shortcut, &QShortcut::activated, m_chatHistory, &ChatHistoryWidget::focusSearch);
    }
    connect(m_chatHistory, &ChatHistoryWidget::modelChanged, this, &MainWindow::onModelChanged);
    connect(m_chatHistory, &ChatHistoryWidget::effortChanged, this, &MainWindow::onEffortChanged);
    leftSplitter->addWidget(m_chatHistory);

    // Right pane: tab widget + input row
    auto* rightSplitter = new QSplitter(Qt::Vertical);

    m_tabWidget = new QTabWidget;
    m_tabWidget->setTabsClosable(false);
    m_tabWidget->tabBar()->setExpanding(false);
    m_tabWidget->setMovable(true);
    m_tabWidget->setUsesScrollButtons(true);
    connect(m_tabWidget, &QTabWidget::tabCloseRequested, this, &MainWindow::closeTab);
    connect(m_tabWidget, &QTabWidget::currentChanged,    this, &MainWindow::onTabChanged);
    rightSplitter->addWidget(m_tabWidget);

    // Input row: each tab gets a composer; the stack displays the active one.
    auto* inputRow = new QWidget;
    auto* inputLayout = new QHBoxLayout(inputRow);
    inputLayout->setContentsMargins(8, 4, 8, 4);
    m_composerStack = new QStackedWidget;
    m_chatInput = new ChatInputWidget; // placeholder before the first tab
    m_composerStack->addWidget(m_chatInput);
    inputLayout->addWidget(m_composerStack);

    m_redactBtn = new QPushButton("Redact");
    m_redactBtn->setFixedHeight(scaledSize(32, m_runtimeUiScale));
    applyPengyIcon(m_redactBtn, "delete", makeTheme(m_config["theme_mode"].toString("system"), m_config["theme_accent"].toString("default")), 16, "muted", "danger");
    m_redactBtn->setToolTip(
        "Delete the last message from the active chat. Repeatable up to "
        "the top — a way to prune context after the model goes down a "
        "wrong path. Wrecks prompt caching for this chat.");
    m_redactBtn->setAccessibleName("Redact last message");
    connect(m_redactBtn, &QPushButton::clicked, this, &MainWindow::redactLast);
    inputLayout->addWidget(m_redactBtn);

    m_stopBtn = new QPushButton("Stop");
    m_stopBtn->setFixedHeight(scaledSize(32, m_runtimeUiScale));
    applyPengyIcon(m_stopBtn, "stop", makeTheme(m_config["theme_mode"].toString("system"), m_config["theme_accent"].toString("default")), 16, "primary_fg", "primary_fg");
    m_stopBtn->setStyleSheet(
        "QPushButton { background-color: #d20f39; color: white; border: none; "
        "border-radius: 8px; padding: 4px 14px; font-weight: bold; font-size: 11pt; }"
        "QPushButton:hover { background-color: #e64553; }");
    m_stopBtn->hide();
    connect(m_stopBtn, &QPushButton::clicked, this, &MainWindow::stopWorker);
    inputLayout->addWidget(m_stopBtn);

    rightSplitter->addWidget(inputRow);
    rightSplitter->setStretchFactor(0, 1);

    // Main splitter
    auto* mainSplitter = new QSplitter(Qt::Horizontal);
    mainSplitter->addWidget(leftSplitter);
    mainSplitter->addWidget(rightSplitter);
    mainSplitter->setStretchFactor(0, 0);
    mainSplitter->setStretchFactor(1, 1);
    mainSplitter->setSizes({300, 800});
    mainLayout->addWidget(mainSplitter);

    // Accept drops anywhere in the window, not just on the input box.
    setAcceptDrops(true);
}

// ── Window-wide drag & drop ────────────────────────────────────────

void MainWindow::dragEnterEvent(QDragEnterEvent* event) {
    ChatInputWidget* composer = activeComposer();
    if (composer && ChatInputWidget::canAcceptDrag(event->mimeData())) {
        composer->showDropCue(true);
        event->acceptProposedAction();
    } else {
        event->ignore();
    }
}

void MainWindow::dragMoveEvent(QDragMoveEvent* event) {
    ChatInputWidget* composer = activeComposer();
    if (composer && ChatInputWidget::canAcceptDrag(event->mimeData()))
        event->acceptProposedAction();
    else
        event->ignore();
}

void MainWindow::dragLeaveEvent(QDragLeaveEvent* event) {
    if (ChatInputWidget* composer = activeComposer()) composer->showDropCue(false);
    event->accept();
}

void MainWindow::dropEvent(QDropEvent* event) {
    ChatInputWidget* composer = activeComposer();
    if (composer) composer->showDropCue(false);
    if (composer && composer->handleDrop(event->mimeData()))
        event->acceptProposedAction();
    else
        event->ignore();
}

// ── Theme ─────────────────────────────────────────────────────────

void MainWindow::applyTheme() {
    int themeScale = m_runtimeUiScale;
    QString themeMode = m_config["theme_mode"].toString("system");
    QString themeAccent = m_config["theme_accent"].toString("default");
    Theme theme = makeTheme(themeMode, themeAccent);
    qApp->setFont(scaledSystemFont(m_runtimeUiScale));
    qApp->setStyleSheet(appStyleSheet(theme, themeScale));
    for (auto& session : m_openTabs)
        if (session.chatInput) session.chatInput->applyTheme(theme, themeScale);
    if (m_chatInput && m_openTabs.isEmpty()) m_chatInput->applyTheme(theme, themeScale);
    if (m_chatHistory) m_chatHistory->applyTheme(theme, themeScale);
    refreshAllTabDots();
    if (m_redactBtn) {
        m_redactBtn->setFixedHeight(scaledSize(32, themeScale));
        applyPengyIcon(m_redactBtn, "delete", theme, 16, "muted", "danger");
    }
    if (m_stopBtn) {
        m_stopBtn->setFixedHeight(scaledSize(32, themeScale));
        m_stopBtn->setStyleSheet(QString(
            "QPushButton { background-color:%1; color:white; border:none; border-radius:8px; padding:4px 14px; font-weight:bold; font-size:11pt; }"
            "QPushButton:hover { background-color:%2; }").arg(theme["danger"], theme["danger_hover"]));
    }
    // Re-theme all open tab chat views
    const QPair<QString, QString> identity = chatIdentity(m_config);
    for (auto& session : m_openTabs) {
        if (session.chatView) {
            session.chatView->applyTheme(theme, themeScale);
            session.chatView->applyIdentity(identity.first, identity.second);
        }
    }
    for (int i = 0; i < m_tabWidget->count(); ++i) {
        if (auto* button = qobject_cast<QToolButton*>(m_tabWidget->tabBar()->tabButton(i, QTabBar::RightSide))) {
            button->setFixedSize(scaledSize(22, m_runtimeUiScale), scaledSize(22, m_runtimeUiScale));
            applyPengyIcon(button, "close", theme, scaledSize(13, m_runtimeUiScale), "muted", "danger");
        }
    }
}

void MainWindow::updateLlmClient() {
    QString ua = m_config.value("user_agent").toString("PengyAgent/1.0");
    int timeout = m_config.value("tool_timeout").toInt(300);
    int outputMax = m_config.value("tool_output_max_chars").toInt(250000);
    int downloadMax = m_config.value("download_max_mb").toInt(100);
    int imageMaxDim = m_config.value("image_max_dimension").toInt(4096);
    double imageMaxMb = m_config.value("image_max_mb").toDouble(4.5);
    int imageQuality = m_config.value("image_quality").toInt(85);
    pengy_tool_set_user_agent(ua.toUtf8().constData());
    pengy_tool_set_timeout(timeout);
    pengy_tool_set_output_max_chars(outputMax);
    pengy_tool_set_download_max_mb(downloadMax);
    // The GUI resizes user attachments itself (pengy_attachment_import_image),
    // but the LLM-side image parts and the read_image tool read these core
    // globals -- the CLI and web set them, so the GUI must too or a configured
    // image_max_dimension/mb/quality is silently ignored for those paths.
    pengy_tool_set_image_limits(static_cast<unsigned int>(imageMaxDim), imageMaxMb,
                                static_cast<unsigned char>(imageQuality));
}

void MainWindow::refreshModelCombo() {
    QByteArray baseUrl = m_config["base_url"].toString().toUtf8();
    char* raw = pengy_models_cached_for(baseUrl.constData());
    QJsonArray arr = QJsonDocument::fromJson(QByteArray(raw)).array();
    pengy_free(raw);

    QStringList models;
    for (const QJsonValue& v : arr) {
        QString id = v.toString();
        if (!id.isEmpty()) models << id;
    }
    m_cachedModels = models;  // modelForSession falls back to the first of these

    TabSession* session = tabForChat(m_activeChatId);
    QString current = session ? modelForSession(session)
                              : m_config["model"].toString();
    m_chatHistory->setModels(models, current);
}

QString MainWindow::modelForSession(TabSession* session) const {
    if (session) {
        QString overrideModel = session->chat["model"].toString();
        if (!overrideModel.isEmpty())
            return overrideModel;
    }
    QString configured = m_config["model"].toString();
    if (!configured.isEmpty())
        return configured;
    // Nothing is configured: the default model is deliberately empty because a
    // local endpoint ships no model of its own.  Use the first model it last
    // advertised rather than sending an empty name -- llm_client refuses that
    // with "pick a model" instructions, and the sidebar must not disagree with
    // what a send would do.  With no cache either, that message is the honest
    // answer.
    return m_cachedModels.isEmpty() ? QString() : m_cachedModels.first();
}

void MainWindow::onModelChanged(const QString& model) {
    QString m = model.trimmed();
    TabSession* session = tabForChat(m_activeChatId);
    if (!session || m.isEmpty())
        return;
    if (session->chat["model"].toString() == m)
        return;
    session->chat["model"] = m;
    QByteArray json = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    pengy_chat_save(json.constData());
    updateQuickSettingsFor(session);
}

void MainWindow::onEffortChanged(const QString& effort) {
    TabSession* session = tabForChat(m_activeChatId);
    if (!session) return;
    if (effort == "global")
        session->chat.remove("reasoning_effort");
    else
        session->chat["reasoning_effort"] = effort;
    QByteArray json = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    pengy_chat_save(json.constData());
    updateQuickSettingsFor(session);
}

void MainWindow::loadChatList() {
    char* json = pengy_chat_index_load();
    m_chats = QJsonDocument::fromJson(QByteArray(json)).array();
    pengy_free(json);
    m_chatHistory->loadChats(m_chats);
}

// ── Tab management ────────────────────────────────────────────────

TabSession* MainWindow::addTab(const QJsonObject& chat, bool switchTo) {
    auto* chatView = new ChatView;

    TabSession session;
    session.chat     = chat;
    session.chatView = chatView;
    // Seed the cumulative token display from what's already on disk, so
    // reopening a chat shows its running total instead of resetting to 0.
    QJsonObject usage = chat["usage"].toObject();
    session.promptTokens = usage["prompt_tokens"].toInt();
    session.completionTokens = usage["completion_tokens"].toInt();

    // Apply theme FIRST so renderNow() uses the correct colours
    int themeScale = m_runtimeUiScale;
    Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                            m_config["theme_accent"].toString("default"));
    chatView->applyTheme(theme, themeScale);
    // Labels come from this node's config, not from the chat.
    const QPair<QString, QString> tabIdentity = chatIdentity(m_config);
    chatView->applyIdentity(tabIdentity.first, tabIdentity.second);

    // Render existing messages
    QJsonArray messages = chat["messages"].toArray();
    for (int i = 0; i < messages.size(); ++i)
        renderMessage(chatView, messages[i].toObject(), i);
    chatView->renderNow();

    QString chatId = chat["id"].toString();
    m_openTabs[chatId] = session;

    QString title = chat["title"].toString("New Chat").left(30);
    buildComposerFor(&m_openTabs[chatId]);
    int idx = m_tabWidget->addTab(chatView, title);
    installTabCloseButton(idx);
    refreshTabDot(&m_openTabs[chatId]);

    if (switchTo)
        m_tabWidget->setCurrentIndex(idx);

    saveOpenTabs();
    return &m_openTabs[chatId];
}

void MainWindow::installTabCloseButton(int index) {
    auto* button = new QToolButton(m_tabWidget->tabBar());
    button->setAutoRaise(true);
    button->setCursor(Qt::ArrowCursor);
    button->setToolTip("Close tab");
    button->setAccessibleName("Close tab");
    button->setFixedSize(scaledSize(22, m_runtimeUiScale), scaledSize(22, m_runtimeUiScale));
    Theme theme = makeTheme(m_config["theme_mode"].toString("system"), m_config["theme_accent"].toString("default"));
    applyPengyIcon(button, "close", theme, scaledSize(13, m_runtimeUiScale), "muted", "danger");
    button->setStyleSheet(QString("QToolButton { background:transparent; border:none; border-radius:5px; padding:3px; } QToolButton:hover { background:%1; }").arg(theme["hover"]));
    connect(button, &QToolButton::clicked, this, [this, button]() {
        QTabBar* bar = m_tabWidget->tabBar();
        for (int i = 0; i < m_tabWidget->count(); ++i)
            if (bar->tabButton(i, QTabBar::RightSide) == button) { closeTab(i); return; }
    });
    m_tabWidget->tabBar()->setTabButton(index, QTabBar::RightSide, button);
}

void MainWindow::closeTab(int index) {
    if (index < 0) return;
    QWidget* w = m_tabWidget->widget(index);
    QString chatId;
    for (auto it = m_openTabs.begin(); it != m_openTabs.end(); ++it) {
        if (it->chatView == w) {
            chatId = it.key();
            break;
        }
    }

    if (chatId.isEmpty()) {
        m_tabWidget->removeTab(index);
        return;
    }

    TabSession& session = m_openTabs[chatId];
    abandonWorkerFor(&session);

    // Save or delete
    bool isEmptyNew = (session.chat["title"].toString() == "New Chat"
                       && session.chat["messages"].toArray().isEmpty());
    if (isEmptyNew) {
        pengy_chat_delete(chatId.toUtf8().constData());
        // addChat() put a row in the sidebar for this chat when it was
        // created; deleting it from disk without also dropping that row
        // left a phantom "New Chat" entry that a later createNewChat()
        // would never recognize as already gone (its dedup check only
        // looks at *open* tabs), so every close-then-reopen added another
        // ghost row -- endless "New Chat" entries piling up in the sidebar.
        m_chatHistory->removeChat(chatId);
    } else {
        QByteArray json = QJsonDocument(session.chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(json.constData());
    }

    m_tabWidget->removeTab(index);
    destroyComposerFor(&m_openTabs[chatId]);
    m_openTabs.remove(chatId);
    saveOpenTabs();

    if (m_tabWidget->count() == 0)
        createNewChat();
}

void MainWindow::onTabChanged(int index) {
    if (index < 0) return;
    QWidget* w = m_tabWidget->widget(index);
    for (auto it = m_openTabs.begin(); it != m_openTabs.end(); ++it) {
        if (it->chatView == w) {
            m_activeChatId = it.key();
            m_chatHistory->selectChatById(it.key());
            if (it->chatInput)
                m_composerStack->setCurrentWidget(it->chatInput);
            updateQuickSettingsFor(&it.value());
            m_stopBtn->setVisible(it->thinking);
            refreshQueueUi(&it.value());
            return;
        }
    }
}

TabSession* MainWindow::tabForChat(const QString& chatId) {
    auto it = m_openTabs.find(chatId);
    return (it != m_openTabs.end()) ? &it.value() : nullptr;
}

ChatInputWidget* MainWindow::composerFor(TabSession* session) const {
    return session ? session->chatInput : nullptr;
}

ChatInputWidget* MainWindow::activeComposer() const {
    auto it = m_openTabs.find(m_activeChatId);
    return it == m_openTabs.end() ? nullptr : it->chatInput;
}

void MainWindow::buildComposerFor(TabSession* session) {
    if (!session || !m_composerStack || session->chatInput) return;
    const QString chatId = session->chat["id"].toString();
    auto* composer = new ChatInputWidget;
    connect(composer, &ChatInputWidget::messageSent, this,
            [this, chatId](const QString& text, const QStringList& images) {
                if (m_activeChatId == chatId) sendMessage(text, images);
            });
    connect(composer, &ChatInputWidget::queueRecallRequested, this,
            [this, chatId](int direction) {
                if (TabSession* current = tabForChat(chatId)) recallQueued(current, direction);
            });
    connect(composer, &ChatInputWidget::emptySubmit, this, [this, chatId] {
        if (TabSession* current = tabForChat(chatId))
            if (!sessionBusy(current)) releaseQueued(current);
    });
    const qulonglong window = m_config["context_windows"].toObject()
                                  .value(m_config["model"].toString()).toVariant().toULongLong();
    composer->setEmbedBudgetBytes(ChatInputWidget::embedBudgetForContext(
        window ? window : m_config["context_window"].toVariant().toULongLong()));
    const Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                                  m_config["theme_accent"].toString("default"));
    composer->applyTheme(theme, m_runtimeUiScale);
    composer->setQueueState(session->queue.previews(), session->queue.held(), sessionBusy(session));
    session->chatInput = composer;
    m_composerStack->addWidget(composer);
}

void MainWindow::destroyComposerFor(TabSession* session) {
    if (!session || !session->chatInput || !m_composerStack) return;
    ChatInputWidget* composer = session->chatInput;
    session->chatInput = nullptr;
    m_composerStack->removeWidget(composer);
    composer->deleteLater();
}

void MainWindow::saveOpenTabs() {
    QJsonArray arr;
    for (const auto& key : m_openTabs.keys())
        arr.append(key);
    m_config["open_tabs"] = arr;
    QByteArray json = QJsonDocument(m_config).toJson(QJsonDocument::Compact);
    pengy_config_save(json.constData());
}

void MainWindow::updateTabTitle(TabSession* session) {
    const QString base = session->chat["title"].toString("New Chat").left(30);
    for (int i = 0; i < m_tabWidget->count(); ++i) {
        if (m_tabWidget->widget(i) == session->chatView) {
            m_tabWidget->setTabText(i, base);
            refreshTabDot(session);
            return;
        }
    }
}

QColor MainWindow::tabStatusColor(TabSession* session) const {
    const Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                                  m_config["theme_accent"].toString("default"));
    if (session && session->toolRunning) return QColor(theme["running"]);
    if (session && session->thinking) return QColor(theme["danger"]);
    return QColor(theme["success_soft"]);
}

QString MainWindow::tabStatusTooltip(TabSession* session) const {
    const QString state = !session ? QStringLiteral("Idle")
        : session->toolRunning ? QStringLiteral("Running Tool…")
        : session->thinking ? QStringLiteral("Thinking…") : QStringLiteral("Idle");
    const QString title = session ? session->chat["title"].toString("New Chat") : QStringLiteral("Chat");
    return QString("%1 — %2").arg(title, state);
}

void MainWindow::refreshTabDot(TabSession* session) {
    if (!session) return;
    for (int i = 0; i < m_tabWidget->count(); ++i) {
        if (m_tabWidget->widget(i) != session->chatView) continue;
        const Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                                      m_config["theme_accent"].toString("default"));
        const QPixmap pm = PengyStatusDot::render(scaledSize(13, m_runtimeUiScale),
            PengyStatusDot::devicePixelRatioFor(m_tabWidget), tabStatusColor(session),
            m_chatHistory->statusDotStyle(), theme["mode"]);
        m_tabWidget->setTabIcon(i, PengyStatusDot::fixedIcon(pm));
        m_tabWidget->setTabToolTip(i, tabStatusTooltip(session));
        return;
    }
}

void MainWindow::refreshAllTabDots() {
    for (auto it = m_openTabs.begin(); it != m_openTabs.end(); ++it) refreshTabDot(&it.value());
}

void MainWindow::loadIntoNewTab(const QString& chatId) {
    // If there's a single empty "New Chat" tab, replace it
    if (m_openTabs.size() == 1) {
        QString onlyId = m_openTabs.firstKey();
        TabSession& onlySession = m_openTabs.first();
        if (onlySession.chat["title"].toString() == "New Chat"
            && onlySession.chat["messages"].toArray().isEmpty()) {
            pengy_chat_delete(onlySession.chat["id"].toString().toUtf8().constData());
            // Same ghost-row leak as closeTab() if the sidebar row (added by
            // createNewChat()'s addChat() call) isn't dropped too.
            m_chatHistory->removeChat(onlySession.chat["id"].toString());
            for (int i = 0; i < m_tabWidget->count(); ++i) {
                if (m_tabWidget->widget(i) == onlySession.chatView) {
                    m_tabWidget->removeTab(i);
                    break;
                }
            }
            destroyComposerFor(&m_openTabs[onlyId]);
            m_openTabs.remove(onlyId);
        }
    }

    char* json = pengy_chat_get(chatId.toUtf8().constData());
    if (!json) return;

    QJsonObject chat = QJsonDocument::fromJson(QByteArray(json)).object();
    pengy_free(json);

    addTab(chat, true);
    m_activeChatId = chatId;
    m_chatHistory->selectChatById(chatId);

    TabSession* session = tabForChat(chatId);
    if (session) updateQuickSettingsFor(session);
}

// ── Message rendering ─────────────────────────────────────────────

// Does an assistant message carry anything a reader can see? Narration, or
// just the thinking a tool-call round wrote: the model wrote no text that
// round, and the collapsed reasoning card is the whole of it (ChatView draws
// the card for a reasoning-only message; the model's reasoning must not be
// dropped the moment the live bubble is replaced by the persisted one).
static bool assistantVisible(const QJsonObject& msg) {
    if (!msg["content"].toString().trimmed().isEmpty()) return true;
    return !msg["reasoning_content"].toString().isEmpty()
        || !msg["reasoning"].toString().isEmpty();
}

// The ChatView display object for an assistant message, carrying whichever
// reasoning field the provider used.
QJsonObject MainWindow::assistantDisplayMessage(const QJsonObject& msg) {
    QJsonObject display;
    display["role"] = "assistant";
    display["content"] = msg["content"].toString();
    if (msg.contains("reasoning_content"))
        display["reasoning_content"] = msg["reasoning_content"];
    else if (msg.contains("reasoning"))
        display["reasoning_content"] = msg["reasoning"];
    // Carried through so the transcript can draw it; the view never writes it
    // back, and the core strips it from anything sent to a provider.
    if (msg.contains("ts")) display["ts"] = msg["ts"];
    return display;
}

void MainWindow::renderMessage(ChatView* view, const QJsonObject& msg, int index) {
    QString role = msg["role"].toString();

    if (role == "user") {
        QJsonObject display;
        display["content"] = msg["content"];
        display["attachments"] = msg["attachments"];
        display["ts"] = msg["ts"];
        view->appendMessage("user", display, false, index);

    } else if (role == "assistant") {
        // Text first, tool cards after: the model wrote its narration *before*
        // deciding on the tool calls in the same message, and that is the order
        // the live run renders it in. A reasoning-only round still gets a card
        // for its reasoning.
        if (assistantVisible(msg))
            view->appendMessage("assistant", assistantDisplayMessage(msg), false, index);

        for (const QJsonValue& tc : msg["tool_calls"].toArray()) {
            QJsonObject tcObj = tc.toObject();
            QJsonObject fn = tcObj["function"].toObject();
            QJsonObject args = QJsonDocument::fromJson(
                fn["arguments"].toString().toUtf8()).object();
            QJsonObject req;
            req["tool_call_id"] = tcObj["id"];
            req["name"] = fn["name"];
            req["args"] = args;
            view->appendMessage("tool_request", req, false);
        }
    } else if (role == "tool") {
        QJsonObject result;
        result["tool_call_id"] = msg["tool_call_id"];
        result["content"] = msg["content"];
        result["declined"] = false;
        view->appendMessage("tool_result", result, false);
    }
}

// ── Chat lifecycle ────────────────────────────────────────────────

void MainWindow::createNewChat() {
    // If any open tab is an empty "New Chat", just switch to it
    for (auto it = m_openTabs.begin(); it != m_openTabs.end(); ++it) {
        if (it->chat["title"].toString() == "New Chat"
            && it->chat["messages"].toArray().isEmpty()) {
            for (int i = 0; i < m_tabWidget->count(); ++i) {
                if (m_tabWidget->widget(i) == it->chatView) {
                    m_tabWidget->setCurrentIndex(i);
                    return;
                }
            }
        }
    }

    char* json = pengy_chat_create("New Chat");
    if (!json) return;

    QJsonObject chat = QJsonDocument::fromJson(QByteArray(json)).object();
    pengy_free(json);

    addTab(chat, true);
    m_activeChatId = chat["id"].toString();
    // A single insert, not a full loadChatList() rebuild: that rebuilds
    // every row in the sidebar (one QWidget with icon-bearing buttons per
    // *existing* chat) and was the dominant cost behind "New Chat feels
    // slow" once the sidebar has more than a handful of chats. The new
    // chat is always the newest, so it always belongs at the top.
    m_chatHistory->addChat(chat["id"].toString(), chat["title"].toString());
    m_chatHistory->selectChatById(m_activeChatId);

    TabSession* session = tabForChat(m_activeChatId);
    if (session) updateQuickSettingsFor(session);
}

void MainWindow::deleteChat(const QString& chatId) {
    char* json = pengy_chat_get(chatId.toUtf8().constData());
    QString title = "this chat";
    if (json) {
        QJsonObject chat = QJsonDocument::fromJson(QByteArray(json)).object();
        title = chat["title"].toString("this chat");
        pengy_free(json);
    }
    QMessageBox::StandardButton reply = QMessageBox::question(
        this, "Delete Chat",
        QString("Delete \"%1\"?\n\nThis cannot be undone.").arg(title),
        QMessageBox::Yes | QMessageBox::Cancel,
        QMessageBox::Cancel);
    if (reply != QMessageBox::Yes) return;

    // Close tab if open
    TabSession* session = tabForChat(chatId);
    if (session) {
        abandonWorkerFor(session);
        for (int i = 0; i < m_tabWidget->count(); ++i) {
            if (m_tabWidget->widget(i) == session->chatView) {
                m_tabWidget->removeTab(i);
                break;
            }
        }
        destroyComposerFor(&m_openTabs[chatId]);
        m_openTabs.remove(chatId);
    }

    pengy_chat_delete(chatId.toUtf8().constData());
    loadChatList();

    if (m_tabWidget->count() == 0)
        createNewChat();

    saveOpenTabs();
}

void MainWindow::onSearchHitSelected(const QString& chatId, const QList<int>& sources,
                                     const QStringList& terms) {
    // A search result was clicked: open its chat and show the hits.
    loadChat(chatId);
    TabSession* session = tabForChat(chatId);
    if (session && !sources.isEmpty()) session->chatView->revealHits(sources, terms);
}

void MainWindow::loadChat(const QString& chatId) {
    TabSession* existing = tabForChat(chatId);
    if (existing) {
        for (int i = 0; i < m_tabWidget->count(); ++i) {
            if (m_tabWidget->widget(i) == existing->chatView) {
                m_tabWidget->setCurrentIndex(i);
                return;
            }
        }
    } else {
        loadIntoNewTab(chatId);
    }
}

void MainWindow::openSettings() {
    SettingsDialog dlg(m_config, this);
    connect(&dlg, &SettingsDialog::bulkRenameRequested, this, [this, &dlg]() { bulkRenameChats(&dlg); });
    if (dlg.exec() == QDialog::Accepted) {
        m_config = dlg.config();
        QByteArray json = QJsonDocument(m_config).toJson(QJsonDocument::Compact);
        pengy_config_save(json.constData());
        if (m_chatHistory)
            m_chatHistory->setStatusDotStyle(m_config["status_dot_style"].toString("circle"));
        applyTheme();
        updateLlmClient();
        loadChatList();
        refreshModelCombo();
        if (!m_activeChatId.isEmpty())
            m_chatHistory->selectChatById(m_activeChatId);
        TabSession* session = tabForChat(m_activeChatId);
        if (session)
            updateQuickSettingsFor(session);
    }
}

void MainWindow::editChat(const QString& chatId) {
    // An open tab's chat is the live copy (it may hold messages the disk
    // hasn't caught up with, and its next save would clobber a title written
    // only to disk), so edit that one when there is one.
    TabSession* session = tabForChat(chatId);
    QJsonObject chat;
    if (session) {
        chat = session->chat;
    } else {
        char* raw = pengy_chat_get(chatId.toUtf8().constData());
        if (!raw) return;
        chat = QJsonDocument::fromJson(QByteArray(raw)).object();
        pengy_free(raw);
    }
    if (chat.isEmpty()) return;

    Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                            m_config["theme_accent"].toString("default"));
    EditChatDialog dlg(chat, m_config["model"].toString(), theme, this);
    if (dlg.exec() != QDialog::Accepted) return;
    const QString title = dlg.title();
    const QString source = dlg.titleSource();
    if (title == chat["title"].toString() && source == chat["title_source"].toString()) return;

    QJsonObject& target = session ? session->chat : chat;
    target["title"] = title;
    if (source.isEmpty()) target.remove("title_source");
    else target["title_source"] = source;
    QByteArray json = QJsonDocument(target).toJson(QJsonDocument::Compact);
    pengy_chat_save(json.constData());
    m_chatHistory->updateChatTitle(chatId, title);
    if (session) updateTabTitle(session);
}

void MainWindow::bulkRenameChats(QWidget* parent) {
    // Settings → UI → Bulk Rename Chats, with the saved default model.
    std::optional<bool> redo = confirmBulkRename(parent, m_config["model"].toString(),
                                                 m_config["base_url"].toString());
    if (!redo) return;
    BulkRenameDialog dlg(ChatTitle::bulkTargets(*redo), *redo,
                         [this](const QString& id, const QString& title) { applyBulkTitle(id, title); },
                         parent);
    dlg.start();
    dlg.exec();
}

void MainWindow::applyBulkTitle(const QString& chatId, const QString& title) {
    // The title is already on disk. An open tab saves its own copy, and one of
    // those saves may have landed between the core's write and this call, so
    // put the title in the copy and write it again.
    if (TabSession* session = tabForChat(chatId)) {
        session->chat["title"] = title;
        session->chat["title_source"] = ChatTitle::kSourceModel;
        QByteArray json = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(json.constData());
        updateTabTitle(session);
    }
    m_chatHistory->updateChatTitle(chatId, title);
}

void MainWindow::openTasks() {
    Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                            m_config["theme_accent"].toString("default"));
    TasksDialog dlg(theme, this);
    connect(&dlg, &TasksDialog::taskPlayed, this, [this](const QString& prompt) {
        sendMessage(prompt, QStringList());
    });
    dlg.exec();
}

// ── Sending messages ──────────────────────────────────────────────

// Enter in the composer. A turn that is already in flight used to be abandoned
// from here (processResponse -> abandonWorkerFor cancels the worker), so typing a
// second thought while the agent worked silently threw the first one away. Now it
// is queued, shown above the composer, and sent when the turn ends.
void MainWindow::sendMessage(const QString& text, const QStringList& images) {
    TabSession* session = tabForChat(m_activeChatId);
    if (!session) return;
    if (sessionBusy(session)) {
        enqueueForTurn(session, text, images);
        return;
    }
    startTurn(session, text, images);
}

bool MainWindow::sessionBusy(TabSession* session) const {
    return session && (session->worker != nullptr || session->thinking);
}

void MainWindow::startTurn(TabSession* session, const QString& text, const QStringList& images) {
    if (!session || session->chat.isEmpty()) return;

    // Build display content with placeholders for images
    QStringList placeholderParts;
    for (const QString& img : images) {
        QString fname = img.section('/', -1);
        placeholderParts.append(QString("[Image: %1]").arg(fname));
    }
    if (!text.isEmpty())
        placeholderParts.append(text);
    QString displayContent = placeholderParts.join("\n");
    QJsonArray attachmentRefs;
    for (const QString& img : images) {
        QByteArray pathBytes = img.toUtf8();
        QByteArray nameBytes = QFileInfo(img).fileName().toUtf8();
        char* imported = pengy_attachment_import_image(pathBytes.constData(), nameBytes.constData(),
            m_config.value("image_max_dimension").toInt(4096), m_config.value("image_max_mb").toDouble(4.5),
            static_cast<unsigned char>(m_config.value("image_quality").toInt(85)));
        if (imported) {
            QJsonDocument refDoc = QJsonDocument::fromJson(QByteArray(imported));
            pengy_free(imported);
            const QJsonObject result = refDoc.object();
            if (result.contains("error")) {
                QMessageBox::warning(this, "Image attachment",
                    QString("Could not import %1: %2").arg(QFileInfo(img).fileName(), result.value("error").toString()));
            } else if (!result.isEmpty()) {
                attachmentRefs.append(result);
            } else {
                QMessageBox::warning(this, "Image attachment", "The image could not be imported and was not sent.");
            }
        } else {
            QMessageBox::warning(this, "Image attachment", "The image could not be imported and was not sent.");
        }
    }

    // Add user message to chat
    QJsonObject userMsg;
    userMsg["role"] = "user";
    userMsg["content"] = text;
    if (!attachmentRefs.isEmpty()) userMsg["attachments"] = attachmentRefs;
    userMsg["ts"] = localTimestamp();
    QJsonArray messages = session->chat["messages"].toArray();
    messages.append(userMsg);
    session->chat["messages"] = messages;
    QJsonObject display;
    display["content"] = text;
    display["attachments"] = attachmentRefs;
    display["ts"] = userMsg["ts"];
    session->chatView->appendMessage("user", display, true, messages.size() - 1);

    // Update title from first message
    if (session->chat["title"].toString() == "New Chat") {
        QString titleSource = text.isEmpty()
            ? (images.isEmpty() ? "" : images[0].section('/', -1))
            : text;
        QString title = titleSource.left(50);
        if (titleSource.length() > 50) title += "...";
        session->chat["title"] = title;
        m_chatHistory->updateChatTitle(session->chat["id"].toString(), title);
        updateTabTitle(session);
    }

    // Save
    QByteArray chatJson = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    pengy_chat_save(chatJson.constData());

    session->thinking = true;
    // A new turn makes the queue live again (a Stop parks it until the user
    // releases it) and the composer has to say that Enter now queues.
    session->queue.setHeld(false);
    updateTabTitle(session);
    updateQuickSettingsFor(session);
    if (session == tabForChat(m_activeChatId)) m_stopBtn->show();
    refreshQueueUi(session);

    // Build API message list
    QJsonArray apiMessages;
    QString sysMsg = m_config["system_message"].toString();
    if (!sysMsg.isEmpty()) {
        char* rendered = pengy_config_render(sysMsg.toUtf8().constData());
        QJsonObject sysObj;
        sysObj["role"] = "system";
        sysObj["content"] = QString::fromUtf8(rendered);
        pengy_free(rendered);
        apiMessages.append(sysObj);
    }

    // Prior messages (all but last), cleaned + elided
    QJsonArray prior;
    for (int i = 0; i < messages.size() - 1; ++i)
        prior.append(messages[i]);

    QByteArray priorJson = QJsonDocument(prior).toJson(QJsonDocument::Compact);
    char* cleaned = pengy_clean_messages(priorJson.constData());
    QJsonArray cleanedMsgs = QJsonDocument::fromJson(QByteArray(cleaned)).array();
    pengy_free(cleaned);
    for (const QJsonValue& v : cleanedMsgs) apiMessages.append(v);

    // Current user message (with real image data if any)
    if (!attachmentRefs.isEmpty()) {
        int maxDim = m_config.value("image_max_dimension").toInt(4096);
        double maxMb = m_config.value("image_max_mb").toDouble(4.5);
        int quality = m_config.value("image_quality").toInt(85);

        QJsonArray contentParts;
        for (const QJsonValue& refValue : attachmentRefs) {
            QJsonObject ref = refValue.toObject();
            QByteArray refJson = QJsonDocument(ref).toJson(QJsonDocument::Compact);
            char* result = pengy_attachment_data_url(refJson.constData(),
                static_cast<unsigned int>(maxDim), maxMb, static_cast<unsigned char>(quality));
            if (result) {
                QString dataUrl = QString::fromUtf8(result);
                pengy_free(result);

                QJsonObject imgPart;
                imgPart["type"] = "image_url";
                QJsonObject imgUrlObj;
                imgUrlObj["url"] = dataUrl;
                imgPart["image_url"] = imgUrlObj;
                contentParts.append(imgPart);
            }
        }
        if (!text.isEmpty()) {
            QJsonObject textPart;
            textPart["type"] = "text";
            textPart["text"] = text;
            contentParts.append(textPart);
        }
        QJsonObject multimodalMsg;
        multimodalMsg["role"] = "user";
        multimodalMsg["content"] = contentParts;
        apiMessages.append(multimodalMsg);
    } else {
        QJsonObject textMsg;
        textMsg["role"] = "user";
        textMsg["content"] = displayContent;
        apiMessages.append(textMsg);
    }

    processResponse(session, apiMessages);
}

// ── Queued input (typed while a turn runs) ───────────────────────

void MainWindow::enqueueForTurn(TabSession* session, const QString& text,
                                const QStringList& images) {
    if (!session) return;
    session->queue.enqueue(text, images);
    refreshQueueUi(session);
}

void MainWindow::refreshQueueUi(TabSession* session) {
    if (!session || !session->chatInput) return;
    session->chatInput->setQueueState(session->queue.previews(), session->queue.held(),
                                      sessionBusy(session));
}

// Send the oldest queued message. Callers check that the tab is idle first: a
// running turn's own end is what releases the queue, and a Stop parks it.
void MainWindow::releaseQueued(TabSession* session) {
    if (!session || sessionBusy(session) || session->chat.isEmpty()) return;
    if (session->queue.isEmpty()) return;
    const QueuedMessage next = session->queue.takeHead();
    session->queue.setHeld(false);
    refreshQueueUi(session);
    startTurn(session, next.text, next.images);
}

// Up (-1) puts the newest queued message back in the composer to edit; Down (+1)
// the oldest. The entry leaves the queue while it is being edited, so pressing
// Enter re-queues it (while the turn runs) and nothing is ever sent twice.
void MainWindow::recallQueued(TabSession* session, int direction) {
    if (!session || session->queue.isEmpty() || !session->chatInput) return;
    ChatInputWidget* composer = session->chatInput;
    if (!composer->composerEmpty()) return;
    const QueuedMessage item = direction < 0 ? session->queue.takeNewest()
                                             : session->queue.takeOldest();
    if (item.text.isEmpty() && item.images.isEmpty()) return;
    composer->setComposerText(item.text);
    if (!item.images.isEmpty()) composer->attachPaths(item.images);
    refreshQueueUi(session);
}

void MainWindow::processResponse(TabSession* session, const QJsonArray& apiMessages) {
    abandonWorkerFor(session);

    auto* worker = new ChatWorker;
    auto* thread = new QThread;
    worker->moveToThread(thread);

    QString chatId = session->chat["id"].toString();
    worker->setRecoveryChatId(chatId);
    m_workerToChat[worker] = chatId;

    QString baseUrl = m_config["base_url"].toString();
    QString apiKey = m_config["api_key"].toString();
    QString model = modelForSession(session);
    QString tc = m_config["tool_confirmation"].toString("none");
    QString re = session->chat["reasoning_effort"].isString()
        ? session->chat["reasoning_effort"].toString()
        : m_config["reasoning_effort"].toString();
    bool preserveReasoning = m_config["preserve_reasoning"].toBool(false);
    bool streamReplies = m_config["stream"].toBool(true);

    connect(thread, &QThread::started, worker, [worker, baseUrl, apiKey, model,
            apiMessages, tc, re, preserveReasoning, streamReplies]() {
        worker->start(baseUrl, apiKey, model, apiMessages, tc, re, preserveReasoning, streamReplies);
    });

    connect(worker, &ChatWorker::eventReceived, this, &MainWindow::onWorkerEvent,
            Qt::QueuedConnection);
    connect(worker, &ChatWorker::finished, this, &MainWindow::onWorkerFinished,
            Qt::QueuedConnection);
    connect(worker, &ChatWorker::errorOccurred, this, &MainWindow::onWorkerError,
            Qt::QueuedConnection);

    thread->start();

    session->worker = worker;
    session->workerThread = thread;
    m_confirmTimer->start();
}

// ── Worker signal handlers ────────────────────────────────────────

void MainWindow::onWorkerEvent(const QString& eventJson) {
    auto* worker = qobject_cast<ChatWorker*>(sender());
    if (!worker) return;

    QString chatId = m_workerToChat.value(worker);
    if (chatId.isEmpty()) return;

    TabSession* session = tabForChat(chatId);
    if (!session) return;

    QJsonObject event = QJsonDocument::fromJson(eventJson.toUtf8()).object();
    QString type = event["type"].toString();

    // Live streaming: coalesce deltas on a 120 ms timer (<= ~8 repaints/s) and
    // paint into the live bubble. Everything here is view state -- the live
    // bubble is never persisted; the finished message replaces it.
    if (type == "delta" || type == "reasoning_delta") {
        const QString text = event["text"].toString();
        if (text.isEmpty()) return;
        if (type == "reasoning_delta") session->streamReasoningPending += text;
        else session->streamPending += text;
        if (session->streamFlushScheduled) return;
        session->streamFlushScheduled = true;
        QTimer::singleShot(120, this, [this, chatId]() {
            if (TabSession* current = tabForChat(chatId)) flushStream(current);
        });
        return;
    }
    if (type == "stream_reset") {
        // A mid-reply drop: the partial answer is discarded before the one
        // retry. The live bubble goes away and a notice card says why.
        endStream(session);
        session->chatView->streamDiscard(false);
        const QString notice = event["message"].toString();
        session->chatView->appendMessageText("notice", notice.isEmpty()
            ? QString::fromUtf8("Connection dropped mid-reply — partial answer discarded, retrying once.")
            : notice);
        return;
    }

    // Tick the token count during the turn: intermediate events (tool_request /
    // question_request) carry the running turn usage, so the sidebar can
    // advance instead of jumping only when control returns to the user. The
    // persisted chat total is the base and is never written here, so repeated
    // events cannot double-count and a failed turn leaves no trace.
    if (event["usage"].isObject()) {
        const QJsonObject turn = event["usage"].toObject();
        const QJsonObject base = session->chat["usage"].toObject();
        session->promptTokens     = base["prompt_tokens"].toInt()     + turn["prompt_tokens"].toInt();
        session->completionTokens = base["completion_tokens"].toInt() + turn["completion_tokens"].toInt();
        if (session == tabForChat(m_activeChatId))
            m_chatHistory->updateTokenUsage(session->promptTokens, session->completionTokens);
    }

    if (type == "final_response") {
        handleFinalResponse(session, event);

    } else if (type == "error") {
        handleTurnError(session, event);

    } else if (type == "context_compacted") {
        // A harness notice, not an assistant turn: render it in its own
        // highlighted card (ChatView's "notice" role) instead of the Assistant
        // bubble it used to be shown as. The tool-output compaction path emits
        // no message, so fall back to the same text as the Python edition --
        // otherwise that path's notice is silently missing entirely.
        QString notice = event["message"].toString();
        if (notice.isEmpty())
            notice = QString("Context recovery — full history retained.");
        session->chatView->appendMessage("notice", notice);
        if (session == tabForChat(m_activeChatId)) {
            m_chatHistory->setThinking(true);
        }

    } else if (type == "retrying") {
        // Backoff on a transient failure (overload, timeout, 5xx, dropped
        // route): surface the wait, don't hang.
        if (session == tabForChat(m_activeChatId)) {
            const QString reason = event["reason"].toString();
            const QString label = reason == QLatin1String("timeout") ? QStringLiteral("Timeout")
                : reason == QLatin1String("server") ? QStringLiteral("Server error")
                : reason == QLatin1String("unreachable") ? QStringLiteral("Unreachable")
                : reason == QLatin1String("empty") ? QStringLiteral("Empty response")
                : QStringLiteral("Overloaded");
            m_chatHistory->setRetrying(
                QString("%1 — retrying in %2s (%3/%4)")
                    .arg(label)
                    .arg(event["delay_secs"].toDouble(), 0, 'f', 1)
                    .arg(event["attempt"].toInt())
                    .arg(event["max_attempts"].toInt()));

        }

    } else if (type == "request_started") {
        // The announced backoff is over and the request is in flight again
        // (a retry, or a context-recovery summary call). Show the honest
        // in-flight state. No delayed timer can race a newer turn.
        if (session == tabForChat(m_activeChatId) && session->thinking && !session->toolRunning)
            m_chatHistory->setThinking(true);

    } else if (type == "tool_request") {
        session->thinking = true;
        session->toolRunning = true;
        updateTabTitle(session);
        // Refresh the status dot *before* unblocking the worker below —
        // setToolRunning() forces an immediate repaint so the orange state
        // is actually visible for auto-approved tools.
        if (session == tabForChat(m_activeChatId))
            updateQuickSettingsFor(session);
        session->chatView->appendMessage("tool_request", event);

        QString name = event["name"].toString();
        QString tc = m_config["tool_confirmation"].toString("none");
        bool skipConfirm = (tc == "all") || session->toolsApprovedForSession ||
            (tc == "safe" && pengy_tool_is_readonly(name.toUtf8().constData()));

        if (skipConfirm) {
            worker->sendConfirmation(true, false);
        } else {
            handleToolConfirm(session, event);
        }

    } else if (type == "assistant_tool_calls") {
        QJsonObject msg = event["message"].toObject();
        endStream(session);
        session->chatView->streamDiscard(false);
        // A narration message is a real assistant turn, so it carries a time.
        if (!msg["content"].toString().trimmed().isEmpty() && !msg.contains("ts"))
            msg["ts"] = localTimestamp();
        // The narration the model wrote alongside its tool calls is persisted
        // and shows on reload, so it has to render live too -- before the tool
        // cards, which is the order it was written in. A round that wrote no
        // narration still carries the thinking the live card was showing.
        if (assistantVisible(msg))
            session->chatView->appendMessage("assistant", assistantDisplayMessage(msg), true,
                                             session->chat["messages"].toArray().size());
        QJsonArray messages = session->chat["messages"].toArray();
        messages.append(msg);
        session->chat["messages"] = messages;
        // Persist mid-turn: a crash or kill between the tool call and its
        // result must not lose the round (the Python edition saves here too).
        QByteArray saved = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(saved.constData());

    } else if (type == "tool_result") {
        session->toolRunning = false;
        session->thinking = true;
        updateTabTitle(session);
        if (session == tabForChat(m_activeChatId))
            updateQuickSettingsFor(session);
        session->chatView->appendMessage("tool_result", event);
        QJsonObject toolMsg;
        toolMsg["role"] = "tool";
        toolMsg["tool_call_id"] = event["tool_call_id"];
        toolMsg["content"] = event["content"];
        // The event carries the creation-time ts; copy it so the persisted
        // stamp is exactly the one the provider view renders.
        if (!event["ts"].toString().isEmpty()) toolMsg["ts"] = event["ts"];
        QJsonArray messages = session->chat["messages"].toArray();
        messages.append(toolMsg);
        session->chat["messages"] = messages;
        // Persist the completed round (see the assistant_tool_calls save).
        QByteArray saved = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(saved.constData());
    }
}

void MainWindow::endStream(TabSession* session) {
    session->streamPending.clear();
    session->streamReasoningPending.clear();
    session->streamFlushScheduled = false;
}

void MainWindow::flushStream(TabSession* session) {
    session->streamFlushScheduled = false;
    const QString reasoning = session->streamReasoningPending;
    const QString text = session->streamPending;
    session->streamReasoningPending.clear();
    session->streamPending.clear();
    if (!reasoning.isEmpty())
        session->chatView->streamAppendReasoning(reasoning, text.isEmpty());
    if (!text.isEmpty())
        session->chatView->streamAppend(text);
}

void MainWindow::handleFinalResponse(TabSession* session, const QJsonObject& response) {
    // The live bubble was view-only; the finished message below replaces it.
    endStream(session);
    QString content = response["content"].toString();
    session->chatView->streamDiscard(content.isEmpty());

    // Accumulate into chat["usage"] rather than overwrite: LLM events report
    // usage per turn, and this label is more useful as "how much context has
    // this whole chat burned through" than "last turn only" -- the same
    // signal that tells you when it's time to /compact or redact. Stored on
    // the chat object (not just session state) so it persists across
    // reloads. Done *before* the message-append save below so both land in
    // the same write instead of the usage total lagging a turn behind.
    QJsonObject usage = response["usage"].toObject();
    QByteArray usageJson = QJsonDocument(usage).toJson(QJsonDocument::Compact);
    QByteArray chatJsonForUsage = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    char* updatedChatRaw = pengy_chat_add_usage(chatJsonForUsage.constData(), usageJson.constData());
    if (updatedChatRaw) {
        session->chat = QJsonDocument::fromJson(QByteArray(updatedChatRaw)).object();
        pengy_free(updatedChatRaw);
    }
    if (response["tokens_per_second"].isDouble())
        session->chat["last_response_tokens_per_second"] = response["tokens_per_second"];
    else
        session->chat.remove("last_response_tokens_per_second");
    QJsonObject cumulative = session->chat["usage"].toObject();
    session->promptTokens = cumulative["prompt_tokens"].toInt();
    session->completionTokens = cumulative["completion_tokens"].toInt();

    if (!content.isEmpty()) {
        QJsonObject asstMsg = response["message"].toObject();
        if (asstMsg.isEmpty()) {
            asstMsg["role"] = "assistant";
            asstMsg["content"] = content;
        }
        if (!asstMsg.contains("ts")) asstMsg["ts"] = localTimestamp();
        QJsonArray messages = session->chat["messages"].toArray();
        messages.append(asstMsg);
        session->chat["messages"] = messages;

        QJsonObject display;
        display["role"] = "assistant";
        display["content"] = content;
        if (asstMsg.contains("reasoning_content"))
            display["reasoning_content"] = asstMsg["reasoning_content"];
        else if (asstMsg.contains("reasoning"))
            display["reasoning_content"] = asstMsg["reasoning"];
        display["ts"] = asstMsg["ts"];
        session->chatView->appendMessage("assistant", display, true, messages.size() - 1);
    }
    // Persist metrics even if the final response has no visible content.
    QByteArray chatJson = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    pengy_chat_save(chatJson.constData());

    if (session == tabForChat(m_activeChatId))
        updateQuickSettingsFor(session);
}

// A failed turn.  The text is Pengy's own (credential failures are translated
// to /apikey instructions, because the endpoint's advice -- "provide your API
// key in an Authorization header" -- is not something a Pengy user can act on)
// or the endpoint's, but never the model's.  So it is shown as an error and
// deliberately *not* appended to the chat: persisting it made a 401 a permanent
// assistant turn that /show, /export and the Web UI read back as something the
// model had said.  Mirrors the Python edition's MainWindow._on_worker_error.
void MainWindow::handleTurnError(TabSession* session, const QJsonObject& event) {
    const bool credential = event["kind"].toString() == "credentials";
    // A partial streamed reply is salvageable on screen but it is NOT an
    // answer: keep the bubble, label it, persist nothing.
    {
        const QString pending = session->streamPending;
        const QString reasoning = session->streamReasoningPending;
        endStream(session);
        if (!reasoning.isEmpty()) session->chatView->streamAppendReasoning(reasoning, false);
        if (!pending.isEmpty()) session->chatView->streamAppend(pending, false);
        session->chatView->streamMarkIncomplete(
            QString::fromUtf8("Incomplete — the reply was cut off and was not saved."));
    }
    session->chatView->appendMessageText(
        "error",
        (credential ? QString::fromUtf8("\u274c ") : QString("Error: "))
            + event["message"].toString());

    // The run died mid-turn: the last assistant message may hold tool_calls
    // with no result behind them, which 400s on the next request -- the same
    // repair the abort path does (stopWorker, below).
    if (!session->chat.isEmpty()) {
        QByteArray priorJson = QJsonDocument(session->chat["messages"].toArray())
                                   .toJson(QJsonDocument::Compact);
        char* cleaned = pengy_clean_messages(priorJson.constData());
        session->chat["messages"] = QJsonDocument::fromJson(QByteArray(cleaned)).array();
        pengy_free(cleaned);
        QByteArray json = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(json.constData());
    }

    session->thinking = false;
    session->toolRunning = false;
    updateTabTitle(session);

    if (session == tabForChat(m_activeChatId)) {
        m_stopBtn->hide();
        updateQuickSettingsFor(session);
    }
    // The turn died mid-flight: hold what the user queued rather than spend it on
    // a chat that just failed. Enter releases the oldest.
    refreshQueueUi(session);
}

void MainWindow::handleToolConfirm(TabSession* session, const QJsonObject& req) {
    Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                            m_config["theme_accent"].toString("default"));

    // Captured before the modal dialog runs: exec() spins a nested event loop,
    // so the worker can be abandoned (Stop, a finished run) while the user is
    // deciding. The answer still belongs to the run that asked for it.
    ChatWorker* worker = session->worker;

    ToolConfirmResult result;
    QDialog* dlg = buildToolConfirmDialog(this, req["name"].toString(),
                                          req["args"].toObject(), theme,
                                          m_runtimeUiScale, &result);
    dlg->exec();
    delete dlg;

    // Approving "don't ask again" is remembered on the tab, not the run: the
    // old per-turn flag was cleared on every model round, so the next bash call
    // in the same chat prompted again. Held in memory only -- a tab closed and
    // reopened, or another tab, starts asking again.
    if (result.confirmed && result.approveSession)
        session->toolsApprovedForSession = true;

    if (worker)
        worker->sendConfirmation(result.confirmed, false);
}

void MainWindow::onWorkerError(const QString& msg) {
    auto* worker = qobject_cast<ChatWorker*>(sender());
    if (!worker) return;

    QString chatId = m_workerToChat.value(worker);
    TabSession* session = tabForChat(chatId);
    if (!session) return;

    session->chatView->appendMessageText("assistant", "Error: " + msg);
    session->thinking = false;
    session->toolRunning = false;
    updateTabTitle(session);

    if (session == tabForChat(m_activeChatId)) {
        m_stopBtn->hide();
        updateQuickSettingsFor(session);
    }
    // A failed turn does not spend the queue: it stays visible, and Enter sends it.
    refreshQueueUi(session);
}

void MainWindow::onWorkerFinished() {
    auto* worker = qobject_cast<ChatWorker*>(sender());
    if (!worker) return;

    QString chatId = m_workerToChat.take(worker);
    TabSession* session = tabForChat(chatId);
    if (!session) {
        // Stale worker — clean up
        if (m_sudoDialogWorker == worker && m_sudoDialog)
            m_sudoDialog->reject();
        if (m_questionDialogWorker == worker && m_questionDialog)
            m_questionDialog->reject();
        worker->deleteLater();
        return;
    }

    if (session->workerThread && session->workerThread->isRunning()) {
        session->workerThread->quit();
        session->workerThread->wait(5000);
    }
    // A modal prompt runs a nested Qt event loop: this slot can run while the
    // user is still looking at it. Dismiss it before retiring the worker.
    if (m_sudoDialogWorker == worker && m_sudoDialog)
        m_sudoDialog->reject();
    if (m_questionDialogWorker == worker && m_questionDialog)
        m_questionDialog->reject();
    session->workerThread = nullptr;
    session->worker = nullptr;
    session->thinking = false;
    session->toolRunning = false;
    updateTabTitle(session);

    if (session == tabForChat(m_activeChatId)) {
        m_stopBtn->hide();
        m_confirmTimer->stop();
        updateQuickSettingsFor(session);
    }

    // The turn ended on its own, so what was typed while it ran goes out now.
    // (A Stop parks the queue instead -- see stopWorker -- and a failed turn holds
    // it for the user to decide.)
    if (!session->queue.isEmpty() && !session->queue.held())
        releaseQueued(session);
    else
        refreshQueueUi(session);

    disconnect(worker, nullptr, this, nullptr);
    worker->deleteLater();
}

// ── Worker lifecycle ──────────────────────────────────────────────

void MainWindow::abandonWorkerFor(TabSession* session) {
    if (!session->worker) return;

    m_workerToChat.remove(session->worker);
    session->worker->cancel();
    if (m_sudoDialogWorker == session->worker && m_sudoDialog)
        m_sudoDialog->reject();
    if (m_questionDialogWorker == session->worker && m_questionDialog)
        m_questionDialog->reject();

    try {
        disconnect(session->worker, nullptr, this, nullptr);
    } catch (...) {}

    if (session->workerThread) {
        session->workerThread->quit();
        m_abandonedWorkers.append({session->workerThread, session->worker});
        connect(session->workerThread, &QThread::finished,
                this, &MainWindow::reapAbandonedWorkers);
    }

    session->worker = nullptr;
    session->workerThread = nullptr;
    // A live streaming bubble belongs to the worker that was filling it.
    // Abandoned mid-stream (Stop, tab closed, worker replaced) it becomes a
    // labelled partial: never extended by a later turn, never persisted.
    if (session->chatView) {
        const QString pending = session->streamPending;
        const QString reasoning = session->streamReasoningPending;
        endStream(session);
        if (!reasoning.isEmpty()) session->chatView->streamAppendReasoning(reasoning, false);
        if (!pending.isEmpty()) session->chatView->streamAppend(pending, false);
        session->chatView->streamMarkIncomplete(
            QString::fromUtf8("Interrupted — partial reply, not saved."));
    }
}

void MainWindow::reapAbandonedWorkers() {
    m_abandonedWorkers.erase(
        std::remove_if(m_abandonedWorkers.begin(), m_abandonedWorkers.end(),
                       [](const AbandonedWorker& aw) {
                           if (!aw.thread->isRunning()) {
                               aw.thread->deleteLater();
                               aw.worker->deleteLater();
                               return true;
                           }
                           return false;
                       }),
        m_abandonedWorkers.end());
}

void MainWindow::stopWorker() {
    TabSession* session = tabForChat(m_activeChatId);
    if (!session) return;

    abandonWorkerFor(session);

    m_stopBtn->hide();
    m_confirmTimer->stop();
    session->thinking = false;
    session->toolRunning = false;
    updateTabTitle(session);
    updateQuickSettingsFor(session);

    // Stop means stop: the queue is parked, not spent, so the next thing that runs
    // is the user's decision. Enter in an empty composer releases it.
    if (!session->queue.isEmpty()) session->queue.setHeld(true);
    refreshQueueUi(session);

    if (!session->chat.isEmpty()) {
        QByteArray priorJson = QJsonDocument(session->chat["messages"].toArray())
                                   .toJson(QJsonDocument::Compact);
        char* cleaned = pengy_clean_messages(priorJson.constData());
        session->chat["messages"] = QJsonDocument::fromJson(QByteArray(cleaned)).array();
        pengy_free(cleaned);
        session->chatView->appendMessageText("assistant", "⏹ *Stopped*");
        QByteArray json = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
        pengy_chat_save(json.constData());
    }
}

void MainWindow::redactLast() {
    // User pressed Redact -- drop the last raw message from the active
    // tab's chat and rebuild the view from what remains.
    //
    // Refused while a turn is in flight: popping messages out from under a
    // running worker (which holds its own snapshot for the whole run) would
    // race with the worker's own saves.
    TabSession* session = tabForChat(m_activeChatId);
    if (!session || session->chat.isEmpty()) return;
    if (session->worker) {
        QMessageBox::information(
            this, "Redact",
            "Cannot redact while a response is in progress. Press Stop first.");
        return;
    }
    QJsonArray messages = session->chat["messages"].toArray();
    if (messages.isEmpty()) return;

    QByteArray json = QJsonDocument(messages).toJson(QJsonDocument::Compact);
    char* redacted = pengy_messages_redact_last(json.constData());
    if (!redacted) return;
    session->chat["messages"] = QJsonDocument::fromJson(QByteArray(redacted)).array();
    pengy_free(redacted);

    QByteArray chatJson = QJsonDocument(session->chat).toJson(QJsonDocument::Compact);
    pengy_chat_save(chatJson.constData());

    session->chatView->clear();
    const QJsonArray remaining = session->chat["messages"].toArray();
    for (int i = 0; i < remaining.size(); ++i)
        renderMessage(session->chatView, remaining[i].toObject(), i);
    session->chatView->renderNow();
}

void MainWindow::handleQuestionRequest(TabSession* session) {
    ChatWorker* worker = session->worker;
    if (!worker) return;
    const QString chatId = session->chat["id"].toString();

    // Parse questions from the shared buffer
    QByteArray qJson = worker->questionJson();
    QJsonDocument qDoc = QJsonDocument::fromJson(qJson);
    QJsonArray questions = qDoc.array();
    if (questions.isEmpty()) {
        worker->sendQuestionAnswers(QStringList());
        return;
    }

    int themeScale = m_runtimeUiScale;
    Theme theme = makeTheme(m_config["theme_mode"].toString("system"),
                            m_config["theme_accent"].toString("default"));

    QDialog dlg(this);
    dlg.setWindowTitle("Pengy — Questions");
    dlg.setModal(true);
    // No window size constraints here on purpose. A toplevel that advertises a
    // maximum width opens at its minimum *height* on COSMIC (cosmic-comp keeps
    // the requested width but substitutes minimumSizeHint().height()), which
    // collapsed the option list to a ~70px sliver. The width cap is applied to
    // the computed content size below instead.
    dlg.setStyleSheet(appStyleSheet(theme, themeScale));

    QVBoxLayout* layout = new QVBoxLayout(&dlg);
    QLabel* header = new QLabel("The assistant needs your input:");
    header->setStyleSheet(QString("color:%1; font-weight:bold; padding:4px;").arg(theme["fg"]));
    layout->addWidget(header);

    QVector<QButtonGroup*> groups;
    QVector<QuestionOtherChoice*> otherChoices;
    QScrollArea* scrollArea = new QScrollArea;
    scrollArea->setWidgetResizable(true);
    QWidget* scrollW = new QWidget;
    QVBoxLayout* scrollL = new QVBoxLayout(scrollW);
    scrollL->setSizeConstraint(QLayout::SetMinAndMaxSize);

    for (int qi = 0; qi < questions.size(); ++qi) {
        QJsonObject q = questions[qi].toObject();
        QString headerText = q["header"].toString();
        QString questionText = q["question"].toString();
        QJsonArray opts = q["options"].toArray();

        QGroupBox* gb = new QGroupBox(headerText);
        gb->setStyleSheet(QString(
            "QGroupBox { color:%1; font-weight:bold; border:1px solid %2; "
            "border-radius:6px; margin-top:8px; padding:12px 8px 8px 8px; } "
            "QGroupBox::title { subcontrol-origin:margin; left:10px; padding:0 4px; }")
            .arg(theme["primary"], theme["border_soft"]));
        QVBoxLayout* gl = new QVBoxLayout(gb);
        QLabel* qLabel = new QLabel(questionText);
        qLabel->setWordWrap(true);
        gl->addWidget(qLabel);
        QButtonGroup* bg = new QButtonGroup(&dlg);
        groups.append(bg);

        for (int oi = 0; oi < opts.size(); ++oi) {
            QJsonObject opt = opts[oi].toObject();
            // WrappingRadio, not QRadioButton: an option is a sentence, and a
            // plain radio button draws it on one line -- which widened the
            // dialog to fit the longest option instead of wrapping it.
            auto* rb = new WrappingRadio(
                optionText(opt["label"].toString(), opt["description"].toString()));
            bg->addButton(rb, oi);
            gl->addWidget(rb);
            if (oi == 0) rb->setChecked(true);
        }
        auto* other = new QuestionOtherChoice(opts.isEmpty());
        bg->addButton(other->radio(), opts.size());
        gl->addWidget(other);
        otherChoices.append(other);
        scrollL->addWidget(gb);
    }
    scrollL->addStretch();
    scrollArea->setWidget(scrollW);
    layout->addWidget(scrollArea, 1);

    QHBoxLayout* btnL = new QHBoxLayout;
    QPushButton* submit = new QPushButton("Submit Answers");
    submit->setStyleSheet(QString(
        "QPushButton{background-color:%1;color:%2;border:none;border-radius:6px;"
        "padding:8px 24px;font-weight:bold;}")
        .arg(theme["primary"], theme["primary_fg"]));
    QPushButton* cancel = new QPushButton("Cancel");
    cancel->setStyleSheet(QString(
        "QPushButton{background-color:%1;color:white;border:none;border-radius:6px;"
        "padding:8px 24px;font-weight:bold;}")
        .arg(theme["danger"]));
    btnL->addWidget(submit);
    btnL->addWidget(cancel);
    layout->addLayout(btnL);

    // Size dialog to fit content, with reasonable limits.
    //
    // resize() alone is only a suggestion on Wayland: COSMIC opens a new
    // toplevel at the minimum size it was told about, so the height we want has
    // to be published as the dialog's minimum. Without that the compositor
    // honours only the bare layout minimum (header + buttons, no choices) and
    // the question list is unreadable.
    scrollW->adjustSize();
    const QSize content = scrollW->sizeHint();
    const QRect avail = screen() ? screen()->availableGeometry() : QRect();
    const int maxW = avail.isValid() ? qMin(750, avail.width() - 60) : 750;
    const int maxH = avail.isValid() ? qMin(650, avail.height() - 60) : 650;
    const int idealW = qBound(qMin(480, maxW), content.width() + 40, maxW);
    const int idealH = qBound(qMin(280, maxH), content.height() + 140, maxH);
    // Keep whole options visible even if the dialog is resized down later.
    scrollArea->setMinimumHeight(qMax(120, idealH - 140));
    dlg.setMinimumSize(qMin(idealW, 560), idealH);
    dlg.resize(idealW, idealH);

    connect(submit, &QPushButton::clicked, &dlg, &QDialog::accept);
    connect(cancel, &QPushButton::clicked, &dlg, &QDialog::reject);

    m_questionDialog = &dlg;
    m_questionDialogWorker = worker;
    const int result = dlg.exec();
    m_questionDialog = nullptr;
    m_questionDialogWorker = nullptr;

    // exec() runs a nested event loop: Stop, tab replacement, or worker
    // completion can retire the worker before the user submits or cancels.
    TabSession* current = tabForChat(chatId);
    if (!current || current->worker != worker || !worker->isQuestionPending()) return;
    if (result == QDialog::Accepted) {
        QStringList answers;
        for (int qi = 0; qi < groups.size(); ++qi) {
            QButtonGroup* bg = groups[qi];
            QuestionOtherChoice* other =
                qi < otherChoices.size() ? otherChoices[qi] : nullptr;
            // Other is checked by its own radio/text field; its answer is the
            // field text, not the "Other" label. Typing in the field selects it.
            if (other && bg->checkedButton() == other->radio()) {
                answers.append(other->answerText());
            } else if (auto* wr = dynamic_cast<WrappingRadio*>(bg->checkedButton())) {
                // WrappingRadio knows the separator it was built with; anything
                // else in the group would not, so fall back to the whole text.
                answers.append(wr->answerText());
            } else if (QAbstractButton* checked = bg->checkedButton()) {
                answers.append(checked->text());
            } else {
                answers.append("");
            }
        }
        bool anyAnswer = false;
        for (const QString& answer : answers)
            if (!answer.trimmed().isEmpty()) { anyAnswer = true; break; }
        // An empty "Other" with nothing typed is not an answer (web parity).
        if (anyAnswer) worker->sendQuestionAnswers(answers);
        else worker->cancelQuestion();
    } else {
        worker->cancelQuestion();
    }
}

void MainWindow::pollToolConfirmation() {
    TabSession* session = tabForChat(m_activeChatId);
    if (!session || !session->worker || m_sudoDialogOpen) return;

    // Check for question request first
    if (session->worker->isQuestionPending()) {
        m_sudoDialogOpen = true;
        handleQuestionRequest(session);
        m_sudoDialogOpen = false;
        return;
    }

    if (!session->worker->isSudoPending()) return;

    m_sudoDialogOpen = true;
    ChatWorker* worker = session->worker;
    const QString chatId = m_activeChatId;

    // Keep a handle so completion, Stop, or tab replacement can dismiss the
    // dialog even while exec() is running its nested event loop.
    const QString host = worker->sudoHost();
    QInputDialog dialog(this);
    dialog.setWindowTitle(host.isEmpty() ? QString("sudo Password")
                                         : QString("sudo Password — %1").arg(host));
    dialog.setLabelText(host.isEmpty() ? QString("Enter sudo password:")
                                       : QString("Enter sudo password for %1:").arg(host));
    dialog.setTextEchoMode(QLineEdit::Password);
    m_sudoDialog = &dialog;
    m_sudoDialogWorker = worker;
    const int result = dialog.exec();
    const QString password = dialog.textValue();
    m_sudoDialog = nullptr;
    m_sudoDialogWorker = nullptr;
    m_sudoDialogOpen = false;

    // The outer tool timeout can end the run while the dialog is open. Never
    // dereference a worker that was retired by the nested event loop, nor send
    // a late password to a different prompt/run.
    TabSession* current = tabForChat(chatId);
    if (!current || current->worker != worker || !worker->isSudoPending()) return;
    if (result == QDialog::Accepted && !password.isEmpty())
        worker->sendSudoPassword(password);
    else
        worker->cancelSudo();
}

// ── Quick settings panel ──────────────────────────────────────────

void MainWindow::updateQuickSettingsFor(TabSession* session) {
    m_chatHistory->updateQuickSettings(
        modelForSession(session),
        session->chat["reasoning_effort"].isString()
            ? session->chat["reasoning_effort"].toString() : QString("global"));

    m_chatHistory->updateTokenUsage(session->promptTokens, session->completionTokens);
    m_chatHistory->updateResponseRate(session->chat["last_response_tokens_per_second"].toDouble(-1));

    if (session->toolRunning)
        m_chatHistory->setToolRunning(true);
    else if (session->thinking)
        m_chatHistory->setThinking(true);
    else
        m_chatHistory->setThinking(false);
}

// ── Clean shutdown ────────────────────────────────────────────────

void MainWindow::closeEvent(QCloseEvent* event) {
    // Save the geometry and open tabs together in one settings write.
    m_config[QLatin1String(kWindowGeometryKey)] =
        QString::fromLatin1(saveGeometry().toBase64());
    saveOpenTabs();
    for (auto& session : m_openTabs) {
        if (!session.chat.isEmpty()) {
            QByteArray json = QJsonDocument(session.chat).toJson(QJsonDocument::Compact);
            pengy_chat_save(json.constData());
        }
    }

    // Dismiss prompts before destroying the window they belong to.
    if (m_questionDialog) m_questionDialog->reject();
    if (m_sudoDialog) m_sudoDialog->reject();

    // Cancel every live worker (open tabs + already-abandoned ones) and wait
    // for its thread to stop, so no QThread is destroyed while still running.
    QList<QThread*> threads;
    for (auto& session : m_openTabs) {
        if (session.worker) session.worker->cancel();
        if (session.workerThread) threads.append(session.workerThread);
    }
    for (const auto& aw : m_abandonedWorkers) {
        if (aw.worker) aw.worker->cancel();
        if (aw.thread) threads.append(aw.thread);
    }
    for (QThread* t : threads) {
        if (t && t->isRunning()) t->quit();
    }
    for (QThread* t : threads) {
        if (t && t->isRunning()) t->wait(3000);
    }

    QMainWindow::closeEvent(event);
}
