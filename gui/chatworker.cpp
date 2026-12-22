#include "chatworker.h"
#include <QDebug>
#include <QJsonDocument>
#include <cstring>

ChatWorker::ChatWorker(QObject* parent) : QObject(parent) {
    m_confirmState.status = 0;
    m_confirmState.yolo_turn = false;
    m_sudoState.status = 0;
    memset(m_sudoState.password, 0, sizeof(m_sudoState.password));
    memset(m_sudoState.host, 0, sizeof(m_sudoState.host));
    m_questionState.status = 0;
    memset(m_questionState.questions_json, 0, sizeof(m_questionState.questions_json));
    memset(m_questionState.answers_json, 0, sizeof(m_questionState.answers_json));
    // Per-run tool context so concurrent tabs don't share a sudo provider or
    // kill each other's subprocesses.  The Rust side clones the Arc internally,
    // so freeing this handle while a run is still in flight is refcount-safe.
    m_run = pengy_run_new();
}

ChatWorker::~ChatWorker() {
    cancel();
    pengy_run_free(m_run);
    m_run = nullptr;
}

void ChatWorker::start(const QString& baseUrl, const QString& apiKey,
                       const QString& model, const QJsonArray& messages,
                       const QString& toolConfirmation, const QString& reasoningEffort,
                       bool preserveReasoning, bool stream) {
    m_baseUrl = baseUrl;
    m_apiKey = apiKey;
    m_model = model;
    m_messagesJson = QJsonDocument(messages).toJson(QJsonDocument::Compact);
    m_toolConfirmation = toolConfirmation;
    m_reasoningEffort = reasoningEffort;
    m_preserveReasoning = preserveReasoning;
    m_stream = stream;
    m_cancelled = false;
    m_confirmState.status = 0;
    m_questionState.status = 0;
    memset(m_questionState.questions_json, 0, sizeof(m_questionState.questions_json));
    memset(m_questionState.answers_json, 0, sizeof(m_questionState.answers_json));

    // Run on a QThread (auto-deleted on finish)
    auto* thread = QThread::create([this] { run(); });
    connect(thread, &QThread::finished, thread, &QObject::deleteLater);
    thread->start();
}

void ChatWorker::cancel() {
    m_cancelled = true;
    pengy_llm_cancel(m_run);   // kills only this run's subprocesses

    // Wake up any waiting confirmation or sudo prompt
    QMutexLocker lock(&m_mutex);
    m_confirmState.status = 3; // declined
    m_sudoState.status = 3;    // cancelled
    m_questionState.status = 3; // cancelled
    m_cond.wakeAll();
}

void ChatWorker::sendSudoPassword(const QString& password) {
    QByteArray pw = password.toUtf8();
    int len = qMin(pw.size(), (int)sizeof(m_sudoState.password) - 1);
    memcpy(m_sudoState.password, pw.constData(), len);
    m_sudoState.password[len] = '\0';
    m_sudoState.status = 2; // provided
}

void ChatWorker::cancelSudo() {
    m_sudoState.status = 3; // cancelled
}

void ChatWorker::sendQuestionAnswers(const QStringList& answers) {
    QJsonArray arr;
    for (const QString& a : answers) arr.append(a);
    QByteArray json = QJsonDocument(arr).toJson(QJsonDocument::Compact);
    int len = qMin(json.size(), (int)sizeof(m_questionState.answers_json) - 1);
    memcpy(m_questionState.answers_json, json.constData(), len);
    m_questionState.answers_json[len] = '\0';
    m_questionState.status = 2; // answered
}

void ChatWorker::cancelQuestion() {
    m_questionState.status = 3; // cancelled
}

void ChatWorker::sendConfirmation(bool confirmed, bool yoloTurn) {
    QMutexLocker lock(&m_mutex);
    m_confirmState.status = confirmed ? 2 : 3;
    m_confirmState.yolo_turn = yoloTurn;
    m_cond.wakeAll();
}

void ChatWorker::run() {
    // C callback invoked from Rust for each LLM event
    auto callback = [](const char* json, void* data) {
        auto* self = static_cast<ChatWorker*>(data);
        if (self->m_cancelled) return;
        emit self->eventReceived(QString::fromUtf8(json));
    };

    QByteArray baseUrl = m_baseUrl.toUtf8();
    QByteArray apiKey = m_apiKey.toUtf8();
    QByteArray model = m_model.toUtf8();
    QByteArray msgs = m_messagesJson.toUtf8();
    QByteArray tc = m_toolConfirmation.toUtf8();
    QByteArray re = m_reasoningEffort.toUtf8();

    bool ok = pengy_llm_chat_run(
        baseUrl.constData(), apiKey.constData(), model.constData(),
        msgs.constData(), tc.constData(), re.constData(), m_preserveReasoning, m_stream,
        &m_confirmState, &m_sudoState, &m_questionState,
        callback, this, m_run
    );

    if (m_cancelled) return;

    if (!ok) {
        emit errorOccurred("LLM chat failed");
    }
    emit finished();
}
