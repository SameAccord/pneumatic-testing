-- Test database for tests/db_checks.rs. Synthetic data only.
-- Batches are separated by lines that hold only GO. Safe to run again: it rebuilds everything.
IF DB_ID('PneumaticTest') IS NULL CREATE DATABASE PneumaticTest;
GO
USE PneumaticTest;
GO
DROP PROCEDURE IF EXISTS dbo.usp_Census, dbo.usp_CensusSummary, dbo.usp_WritesAudit, dbo.usp_Slow,
    dbo.usp_Fails, dbo.usp_ReturnsStatus, dbo.usp_RollsBackItself, rpt.usp_Empty;
DROP TABLE IF EXISTS dbo.SyncLog, dbo.Patients, dbo.PatientsCopy, dbo.AuditLog;
GO
IF SCHEMA_ID('rpt') IS NULL EXEC('CREATE SCHEMA rpt');
GO
CREATE TABLE dbo.SyncLog (
    Id int IDENTITY PRIMARY KEY,
    FinishedUtc datetime2 NOT NULL,
    FinishedLocal datetime2 NOT NULL,
    FinishedOffset datetimeoffset NOT NULL,
    Status varchar(10) NOT NULL
);
INSERT dbo.SyncLog (FinishedUtc, FinishedLocal, FinishedOffset, Status) VALUES
    (DATEADD(MINUTE, -2, SYSUTCDATETIME()), DATEADD(MINUTE, -2, SYSDATETIME()), DATEADD(MINUTE, -2, SYSDATETIMEOFFSET()), 'OK'),
    (DATEADD(DAY, -3, SYSUTCDATETIME()), DATEADD(DAY, -3, SYSDATETIME()), DATEADD(DAY, -3, SYSDATETIMEOFFSET()), 'FAILED');

CREATE TABLE dbo.Patients (
    PatientId int PRIMARY KEY,
    Unit varchar(20) NOT NULL,
    Name nvarchar(100) NULL,
    AdmitDate date NOT NULL
);
INSERT dbo.Patients VALUES
    (1, 'ICU', N'Example, Alice', '2026-01-02'),
    (2, 'ICU', NULL, '2026-01-05'),
    (3, 'MED', N'Sample, Bob', '2026-02-10');

CREATE TABLE dbo.PatientsCopy (
    PatientId int PRIMARY KEY,
    Unit varchar(20) NOT NULL,
    Name nvarchar(100) NULL,
    AdmitDate date NOT NULL
);
-- one patient missing, one name different
INSERT dbo.PatientsCopy VALUES
    (1, 'ICU', N'Example, Alice', '2026-01-02'),
    (3, 'MED', N'Sample, Robert', '2026-02-10');

CREATE TABLE dbo.AuditLog (Id int IDENTITY PRIMARY KEY, Note nvarchar(100) NOT NULL);
GO
CREATE PROCEDURE dbo.usp_Census @Unit varchar(20), @AdmittedSince date = NULL, @MaxRows int = 100
AS
BEGIN
    SET NOCOUNT ON;
    SELECT TOP (@MaxRows) PatientId, Unit, Name, AdmitDate
    FROM dbo.Patients
    WHERE Unit = @Unit AND (@AdmittedSince IS NULL OR AdmitDate >= @AdmittedSince)
    ORDER BY PatientId;
    RETURN 0;
END
GO
CREATE PROCEDURE dbo.usp_CensusSummary
AS
BEGIN
    SET NOCOUNT ON;
    SELECT Unit, COUNT(*) AS Patients FROM dbo.Patients GROUP BY Unit;
    SELECT MAX(FinishedUtc) AS LastSync FROM dbo.SyncLog WHERE Status = 'OK';
END
GO
-- Writes: the checks must leave nothing behind (transaction rollback).
CREATE PROCEDURE dbo.usp_WritesAudit @Note nvarchar(100)
AS
BEGIN
    SET NOCOUNT ON;
    INSERT dbo.AuditLog (Note) VALUES (@Note);
    SELECT COUNT(*) AS AuditRows FROM dbo.AuditLog;
END
GO
CREATE PROCEDURE dbo.usp_Slow
AS
BEGIN
    SET NOCOUNT ON;
    WAITFOR DELAY '00:00:03';
    SELECT 1 AS Done;
END
GO
CREATE PROCEDURE dbo.usp_Fails
AS
BEGIN
    RAISERROR('synthetic failure for the test', 16, 1);
    RETURN 5;
END
GO
CREATE PROCEDURE dbo.usp_ReturnsStatus
AS
BEGIN
    SET NOCOUNT ON;
    SELECT 1 AS One;
    RETURN 3;
END
GO
-- Ends any open transaction itself, which breaks the check's own rollback transaction.
CREATE PROCEDURE dbo.usp_RollsBackItself
AS
BEGIN
    SET NOCOUNT ON;
    BEGIN TRANSACTION;
    SELECT 1 AS One;
    ROLLBACK TRANSACTION;
END
GO
CREATE PROCEDURE rpt.usp_Empty
AS
BEGIN
    SET NOCOUNT ON;
    SELECT CAST(NULL AS int) AS Id, CAST(NULL AS nvarchar(10)) AS Label WHERE 1 = 0;
END
GO
